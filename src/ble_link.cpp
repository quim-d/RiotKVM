#include "ble_link.h"
#include "version.h"
#include "hid_dev.h"
#include "sd_msc.h"
#include "kvm_mode.h"
#include "led_cfg.h"
#include "dev_name.h"
#include "owners.h"
#include "tusb.h"
#include "esp_timer.h"
#include "esp_random.h"
#include "nimble/nimble_port.h"
#include "nimble/nimble_port_freertos.h"
#include "host/ble_hs.h"
#include "host/ble_uuid.h"
#include "host/util/util.h"
#include "services/gap/ble_svc_gap.h"
#include "services/gatt/ble_svc_gatt.h"

// El core libera la memoria del controlador BT al arrancar salvo que bleInUse() sea true (si no, nimble_port_init falla y cae)
extern "C" bool bleInUse(void) { return true; }

namespace blelink {
namespace {

constexpr uint8_t PROTO_VER = RIOTKVM_BLE_PROTO, FW_MAJOR = RIOTKVM_FW_MAJOR, FW_MINOR = RIOTKVM_FW_MINOR, FW_PATCH = RIOTKVM_FW_PATCH;
constexpr uint16_t NONE = 0xFFFF;
constexpr size_t MAXW = 253;  // ATT_MTU preferido 256 - 3
// Conexiones a la vez (docs/PROPIEDAD.md): la libreria precompilada de pioarduino trae CONFIG_BT_NIMBLE_MAX_CONNECTIONS = 3
// (y CONFIG_BT_CTRL_BLE_MAX_ACT = 6: 3 conexiones + el anuncio caben). Solo UNA autenticada.
constexpr int MAXC = 3;
constexpr uint32_t AUTH_MS = 5000;   // una conexion que no se autentica en 5 s se corta

// op de CMD
enum : uint8_t { OP_KEY_DOWN = 1, OP_KEY_UP, OP_RELEASE_ALL, OP_MOUSE_REL, OP_MOUSE_ABS, OP_BTN_REL, OP_BTN_ABS, OP_WHEEL,
                 OP_PING = 0x10, OP_GET_STATE, OP_SET_MODE, OP_SET_LED, OP_SET_NAME, OP_SYNC, OP_GET_STATS,
                 OP_HELLO = 0x20, OP_AUTH, OP_PAIR, OP_OWNERS = 0x24, OP_FORGET };
// op de EVT
enum : uint8_t { EV_STATE = 0x81, EV_PONG, EV_ERR, EV_SYNCED, EV_STATS, EV_CHALLENGE, EV_AUTHED, EV_PAIR_OK, EV_NEED_AUTH, EV_OWNER };
enum : uint8_t { E_BUSY = 1, E_RANGE, E_UNKNOWN_OP, E_MALFORMED, E_NO_HOST, E_NO_HID, E_BOOT_PROTO, E_ROLLOVER,
                 E_NOT_OWNER, E_NOT_PAIRING, E_FULL, E_AUTH };

// UUID 7d0d1000-9b6e-4b7a-8d3f-2a5c6e1f00NN en orden LSB primero
#define KVM_UUID(n) BLE_UUID128_INIT(n, 0x00, 0x1f, 0x6e, 0x5c, 0x2a, 0x3f, 0x8d, 0x7a, 0x4b, 0x6e, 0x9b, 0x00, 0x10, 0x0d, 0x7d)
const ble_uuid128_t uSvc = KVM_UUID(0x01), uCmd = KVM_UUID(0x02), uEvt = KVM_UUID(0x03), uInfo = KVM_UUID(0x04);

struct Item { uint8_t li; uint8_t len; uint32_t gen; int64_t t; uint8_t d[MAXW]; };
QueueHandle_t q = nullptr;
TaskHandle_t loopT = nullptr;

// Un hueco por conexion. La tarea NimBLE (GAP) escribe h/at/gen/mtu/sub; el estado del protocolo es solo de loop().
// `gen` sube en cada CONNECT del hueco: loop() sabe asi si un dato o su estado son de esta conexion o de la anterior.
enum : uint8_t { S_NEW, S_CHAL, S_AUTH, S_DEAD };   // S_DEAD = desplazada o con un bloque que no descifra
struct Link {
  volatile uint16_t h = NONE, mtu = 23; volatile uint32_t at = 0, gen = 0; volatile bool sub = false, subNew = false;
  uint32_t seen = 0;            // gen para la que vale lo de abajo
  uint8_t st = S_NEW; bool killed = false; uint32_t deadline = 0;
  uint8_t cid[owners::CID_LEN], nc[16], nd[16]; int owner = -1;
  uint8_t rop = 0, rpart = 0, rlen = 0, rbuf[80];   // reensamblado de trozos (HELLO, PAIR)
  psa_key_id_t kcd = 0, kdc = 0; uint64_t rx = 0, tx = 0;
};
Link L[MAXC];
int authL = -1;                            // hueco autenticado (solo loop())
int exL = -1;                              // hueco cuyos registros se estan ejecutando (destino de ERR)
volatile uint16_t cur = NONE;              // handle de la conexion AUTENTICADA (NONE = ninguna); DISCONNECT lo limpia
volatile bool stateForce = false, lostWrite = false;
volatile bool g_cliRelease = false;        // se fue el cliente autenticado: soltar teclas y botones desde loop()
volatile uint16_t g_mtu = 23, g_itvl = 0, g_lat = 0;
volatile int g_updRc = -1;                 // rc del ultimo ble_gap_update_params (0 = peticion aceptada por el controlador)
volatile uint32_t g_connAt = 0, g_updAt = 0, g_updTries = 0, g_updEvents = 0;
struct Hv { uint32_t ms; uint16_t itvl; uint8_t st; }; Hv hist[8]; volatile uint8_t histN = 0;   // historial de cambios de intervalo
volatile bool g_slowAdv = true;            // anuncio lento mientras hay cliente (menos competencia con los eventos de conexion)
volatile uint16_t g_wantItvl = 6, g_wantMax = 6;          // 6 x 1,25 = 7,5 ms
// macOS solo acepta intervalos de 15 ms o mas: rechaza 7,5 ms y deja el enlace en 30 ms (~15 ordenes/s con escritura con
// respuesta). Tras FALLBACK_TRIES intentos (~4 s) se pide 15 ms, que macOS concede. Windows rechaza a veces el primero y
// concede 7,5 ms hacia los 2 s: por eso no se cambia antes.
constexpr uint16_t FALLBACK_ITVL = 12;   // 12 x 1,25 = 15 ms
constexpr uint32_t FALLBACK_TRIES = 10;
uint16_t wantMax() { return (g_updTries >= FALLBACK_TRIES && g_wantMax < FALLBACK_ITVL) ? FALLBACK_ITVL : g_wantMax; }
uint16_t wantMin() { return (g_updTries >= FALLBACK_TRIES && g_wantMax < FALLBACK_ITVL) ? FALLBACK_ITVL : g_wantItvl; }
void requestParams(uint16_t h, bool count = true) {   // 7,5 ms (o 15 ms si el host lo rechaza), latencia 0, timeout 4 s
  struct ble_gap_upd_params up = {};
  up.itvl_min = wantMin(); up.itvl_max = wantMax(); up.latency = 0; up.supervision_timeout = 400;
  up.min_ce_len = 0; up.max_ce_len = 0;
  int rc = ble_gap_update_params(h, &up);
  if (count) { g_updRc = rc; g_updAt = millis(); g_updTries++; }
}
void readConn(uint16_t h) { struct ble_gap_conn_desc d; if (ble_gap_conn_find(h, &d) == 0) { g_itvl = d.conn_itvl; g_lat = d.conn_latency; } }
uint16_t evtHandle = 0;
uint8_t ownType = 0;
Stats st{};
SemaphoreHandle_t advMx = nullptr;         // advStart() se llama desde la tarea NimBLE y desde loop()
static RTC_NOINIT_ATTR volatile int rtcStage;  // ultimo paso alcanzado (sobrevive a un reset por WDT)
int dInit = -99, dCount = -99, dAdd = -99, dAdv = -99; volatile int dSync = 0;

// ---- ruta de loop(): ejecutar registros ----
uint8_t errCode(kvmhid::Res r) {
  switch (r) {
    case kvmhid::H_BUSY: return E_BUSY;
    case kvmhid::H_NOHOST: return E_NO_HOST;
    case kvmhid::H_BOOT: return E_BOOT_PROTO;
    case kvmhid::H_FULL: return E_ROLLOVER;
    case kvmhid::H_NOHID: return E_NO_HID;
    default: return 0;
  }
}

// Una notificacion a la conexion del hueco i. Autenticada: UN bloque AES-128-CCM (registros || tag 8). El contador solo
// avanza si NimBLE acepta la notificacion (si no, el bloque no ha salido y no hay nonce repetido ni desincronizacion).
bool notifyTo(int i, const uint8_t* d, size_t n) {
  if (i < 0 || i >= MAXC) return false;
  Link& c = L[i];
  uint16_t h = c.h;
  if (h == NONE || !c.sub || c.st == S_DEAD) return false;
  struct os_mbuf* om;
  if (c.st == S_AUTH) {
    if (n + owners::TAG_LEN > (size_t)c.mtu - 3) { st.tooBig++; return false; }   // no cabe en una notificacion
    uint8_t b[MAXW];
    if (!owners::ccmSeal(c.kdc, 1, c.tx, d, n, b)) return false;
    om = ble_hs_mbuf_from_flat(b, n + owners::TAG_LEN);
  } else om = ble_hs_mbuf_from_flat(d, n);
  if (!om) return false;
  st.notifies++;
  if (ble_gatts_notify_custom(h, evtHandle, om) != 0) return false;
  if (c.st == S_AUTH) c.tx++;
  return true;
}
bool notifyRaw(const uint8_t* d, size_t n) { return notifyTo(authL, d, n); }   // al cliente autenticado

int errTokens = 20; uint32_t errRefill = 0;
void sendErrTo(int i, uint8_t op, uint8_t code) {
  uint32_t now = millis();
  if (now - errRefill >= 50) { errRefill = now; if (errTokens < 20) errTokens++; }
  if (errTokens <= 0) return;
  errTokens--; st.errsSent++;
  uint8_t b[4] = {EV_ERR, 2, op, code};
  notifyTo(i, b, 4);
}
void sendErr(uint8_t op, uint8_t code) { sendErrTo(exL, op, code); }
void sendNeedAuth(int i) { uint8_t b[2] = {EV_NEED_AUTH, 0}; notifyTo(i, b, 2); }

void stateBytes(uint8_t* o) {  // 3 bytes
  uint8_t f = 0;
  if (tud_mounted()) f |= 1;
  if (tud_suspended()) f |= 2;
  if (sdmsc::ready()) f |= 4;
  if (kvmhid::bootProtocol()) f |= 8;
  if (kvmmode::hid()) f |= 16;
  if (kvmmode::sd()) f |= 32;
  o[0] = f; o[1] = kvmhid::leds(); o[2] = kvmmode::current();
}

uint8_t lastState[3] = {0xFF, 0xFF, 0xFF};
uint32_t lastStateMs = 0;
// Contadores por BLE (#4): tres paginas para que cada notificacion quepa en el MTU minimo (23 -> 20 B de datos).
void sendStats() {
  uint32_t sent[3], fail[3], busy;
  kvmhid::reportCounts(sent, fail, &busy);
  const uint32_t pages[3][4] = {
    {sent[0], fail[0], sent[1], fail[1]},
    {sent[2], fail[2], busy, kvmhid::stats().bootDropped},
    {st.records, st.dropped, st.malformed + st.unknown, st.connects},
  };
  for (uint8_t i = 0; i < 3; i++) {
    uint8_t b[19] = {EV_STATS, 17, i};
    for (int k = 0; k < 4; k++) { uint32_t v = pages[i][k]; b[3 + k * 4] = v; b[4 + k * 4] = v >> 8; b[5 + k * 4] = v >> 16; b[6 + k * 4] = v >> 24; }
    notifyRaw(b, sizeof b);
  }
}

void sendState() {
  uint8_t b[5] = {EV_STATE, 3};
  stateBytes(b + 2);
  memcpy(lastState, b + 2, 3); lastStateMs = millis();
  notifyRaw(b, 5);
}

// movimiento relativo agrupado dentro de una escritura
struct Acc { int x = 0, y = 0, w = 0, p = 0; bool any = false; };
int clampi(int v, int lo, int hi) { return v < lo ? lo : v > hi ? hi : v; }
void flushRel(Acc& a) {
  while (a.any) {
    int sx = clampi(a.x, -127, 127), sy = clampi(a.y, -127, 127), sw = clampi(a.w, -127, 127), sp = clampi(a.p, -127, 127);
    kvmhid::Res r = kvmhid::mouseRel((int8_t)sx, (int8_t)sy, (int8_t)sw, (int8_t)sp);
    if (r != kvmhid::H_OK) { sendErr(OP_MOUSE_REL, errCode(r)); a = Acc(); return; }
    a.x -= sx; a.y -= sy; a.w -= sw; a.p -= sp;
    a.any = a.x || a.y || a.w || a.p;
  }
  a = Acc();
}

// SYNC: se contesta cuando el host USB ha recogido TODOS los informes anteriores (o al vencer el plazo).
struct Sync { bool on = false; uint16_t conn = 0xFFFF; uint8_t seq[2] = {0, 0}; uint32_t t0 = 0; } sync_;
constexpr uint32_t SYNC_MS = 1500;
void serviceSync() {
  if (!sync_.on) return;
  if (sync_.conn != cur || cur == NONE) { sync_.on = false; return; }
  uint8_t code = 0;
  if (!tud_mounted()) code = E_NO_HOST;
  else if (kvmhid::enabled() && !kvmhid::idle()) {
    if (millis() - sync_.t0 < SYNC_MS) return;
    code = E_BUSY;
  } else if (tud_suspended()) code = E_BUSY;
  sync_.on = false;
  uint8_t b[5] = {EV_SYNCED, 3, sync_.seq[0], sync_.seq[1], code};
  notifyRaw(b, 5);
}

// OWNERS: un EVT OWNER por propietario, `slot:u8, client_id:8, nlen:u8, nombre` en trozos [parte:u8][..16 B]. El trozo
// se ajusta al MTU para que cada registro vaya en una notificacion cifrada (con MTU 23: 9 B por trozo).
void sendOwners() {
  if (authL < 0) return;
  int cs = (int)L[authL].mtu - 3 - (int)owners::TAG_LEN - 3; if (cs > 16) cs = 16;
  if (cs < 1) return;
  for (int s = 0; s < owners::MAX; s++) {
    owners::Owner o;
    if (!owners::get(s, &o)) continue;
    uint8_t m[2 + owners::CID_LEN + owners::MAX_NAME]; size_t ml = 0;
    m[ml++] = (uint8_t)s; memcpy(m + ml, o.cid, owners::CID_LEN); ml += owners::CID_LEN; m[ml++] = o.nlen;
    memcpy(m + ml, o.name, o.nlen); ml += o.nlen;
    for (size_t off = 0, part = 0; off < ml; off += cs, part++) {
      size_t k = ml - off < (size_t)cs ? ml - off : (size_t)cs;
      uint8_t b[3 + 16] = {EV_OWNER, (uint8_t)(1 + k), (uint8_t)part};
      memcpy(b + 3, m + off, k);
      notifyRaw(b, 3 + k);
    }
    owners::wipe(&o, sizeof o);   // la copia lleva la clave K
  }
}

void execute(const uint8_t* d, size_t n) {
  Acc acc;
  size_t i = 0;
  while (i < n) {
    if (i + 2 > n) { st.malformed++; sendErr(0, E_MALFORMED); break; }
    uint8_t op = d[i], len = d[i + 1];
    if (i + 2 + len > n) { st.malformed++; sendErr(op, E_MALFORMED); break; }
    const uint8_t* p = d + i + 2;
    i += 2 + len;
    st.records++;
    if (op != OP_MOUSE_REL && op != OP_WHEEL) flushRel(acc);
    kvmhid::Res r = kvmhid::H_OK; uint8_t err = 0;
    switch (op) {
      case OP_KEY_DOWN: case OP_KEY_UP:
        if (len != 1) { err = E_MALFORMED; break; }
        if (!((p[0] >= 1 && p[0] <= 0xA4) || (p[0] >= 0xE0 && p[0] <= 0xE7))) { err = E_RANGE; break; }
        r = op == OP_KEY_DOWN ? kvmhid::kbdPressRaw(p[0]) : kvmhid::kbdReleaseRaw(p[0]);
        break;
      case OP_RELEASE_ALL:
        if (len != 0) { err = E_MALFORMED; break; }
        kvmhid::releaseAllQueued(); break;   // detras de lo pendiente: soltar no se come las ultimas teclas
      case OP_MOUSE_REL:
        if (len != 2 && len != 4) { err = E_MALFORMED; break; }
        acc.x += (int8_t)p[0]; acc.y += (int8_t)p[1];
        if (len == 4) { acc.w += (int8_t)p[2]; acc.p += (int8_t)p[3]; }
        acc.any = true; break;
      case OP_MOUSE_ABS: {
        if (len != 4 && len != 6) { err = E_MALFORMED; break; }
        int x = p[0] | (p[1] << 8), y = p[2] | (p[3] << 8);
        r = kvmhid::mouseAbs((int16_t)clampi(x, 0, 32767), (int16_t)clampi(y, 0, 32767),
                             len == 6 ? clampi((int8_t)p[4], -127, 127) : 0, len == 6 ? clampi((int8_t)p[5], -127, 127) : 0);
        break; }
      case OP_BTN_REL: case OP_BTN_ABS:
        if (len != 1) { err = E_MALFORMED; break; }
        if (p[0] > 0x1F) { err = E_RANGE; break; }
        r = op == OP_BTN_REL ? kvmhid::mouseRelButtons(p[0]) : kvmhid::mouseAbsButtons(p[0]);
        break;
      case OP_WHEEL:
        if (len != 2) { err = E_MALFORMED; break; }
        acc.w += (int8_t)p[0]; acc.p += (int8_t)p[1]; acc.any = true; break;
      case OP_PING: {
        if (len != 2) { err = E_MALFORMED; break; }
        uint32_t t = (uint32_t)esp_timer_get_time();
        uint8_t b[8] = {EV_PONG, 6, p[0], p[1], (uint8_t)t, (uint8_t)(t >> 8), (uint8_t)(t >> 16), (uint8_t)(t >> 24)};
        notifyRaw(b, 8); break; }
      case OP_GET_STATE:
        if (len != 0) { err = E_MALFORMED; break; }
        sendState(); break;
      case OP_SET_MODE:
        if (len != 1) { err = E_MALFORMED; break; }
        if (!kvmmode::request(p[0])) err = E_RANGE;
        break;
      case OP_SET_LED:   // mode, r, g, b, bright (sin respuesta; el estado se lee en INFO [8..12])
        if (len != 5) { err = E_MALFORMED; break; }
        if (!ledcfg::set(ledcfg::Cfg{p[0], p[1], p[2], p[3], p[4]})) err = E_RANGE;
        break;
      case OP_SET_NAME:  // len:u8 + bytes (len 0 = RiotKVM); sin respuesta; el nombre se lee en INFO [13..]
        if (len < 1 || p[0] != len - 1) { err = E_MALFORMED; break; }
        if (!devname::set(p + 1, p[0])) err = E_RANGE;
        break;
      case OP_GET_STATS: // [] leer, [1] poner a cero; responde 3 EVT STATS (page:u8 + 4 x u32: cabe con MTU 23)
        if (len > 1 || (len == 1 && p[0] != 1)) { err = E_MALFORMED; break; }
        if (len == 1) { kvmhid::resetStats(); resetStats(); }
        sendStats(); break;
      case OP_SYNC:      // seq:u16; respuesta EVT SYNCED cuando el host ha recogido lo anterior
        if (len != 2) { err = E_MALFORMED; break; }
        sync_.on = true; sync_.conn = cur; sync_.seq[0] = p[0]; sync_.seq[1] = p[1]; sync_.t0 = millis();
        break;
      case OP_OWNERS:    // lista de propietarios: un EVT OWNER por cada uno (sin marca de fin: PING detras si hace falta)
        if (len != 0) { err = E_MALFORMED; break; }
        sendOwners(); break;
      case OP_FORGET: {  // slot:u8 (0xFF = el propio cliente: «Liberar este dongle»)
        if (len != 1) { err = E_MALFORMED; break; }
        int s = p[0] == 0xFF ? (authL >= 0 ? owners::find(L[authL].cid) : -1) : p[0];
        if (!owners::forget(s)) err = E_RANGE;   // el corte de una sesion cuyo propietario se borra lo hace service()
        break; }
      default:
        st.unknown++; err = E_UNKNOWN_OP; break;
    }
    if (r != kvmhid::H_OK) err = errCode(r);
    if (err) sendErr(op, err);
  }
  flushRel(acc);
}

// ---- antes de autenticar (docs/PROPIEDAD.md): solo HELLO, AUTH y PAIR, en claro. Nada de esto llega al HID ----
void freeKeys(Link& c) { owners::ccmFree(&c.kcd); owners::ccmFree(&c.kdc); }
void resetLink(int i, uint32_t g) {   // estado nuevo para la conexion `g` del hueco i
  Link& c = L[i];
  freeKeys(c);
  if (authL == i) authL = -1;
  c.seen = g; c.st = S_NEW; c.killed = false; c.owner = -1; c.rop = 0; c.rlen = 0; c.rx = c.tx = 0;
  c.deadline = c.at + AUTH_MS;
  memset(c.nc, 0, sizeof c.nc); memset(c.nd, 0, sizeof c.nd);
}
void kill(int i) {   // cortar la conexion del hueco i (una vez)
  Link& c = L[i]; uint16_t h = c.h;
  if (h != NONE && !c.killed) { c.killed = true; ble_gap_terminate(h, BLE_ERR_REM_USER_CONN_TERM); }
}

// Trozos [parte:u8][..16 B] de un mensaje largo (HELLO, PAIR): parte 0 empieza de cero, las demas van seguidas.
// Devuelve false si el trozo es invalido (y responde ERR MALFORMED).
bool chunk(int i, uint8_t op, const uint8_t* p, uint8_t len) {
  Link& c = L[i];
  bool ok = len >= 2 && len <= 17;
  if (ok && p[0] == 0) { c.rop = op; c.rlen = 0; }
  else if (ok) ok = c.rop == op && p[0] == (uint8_t)(c.rpart + 1);
  if (ok) ok = c.rlen + (len - 1) <= sizeof c.rbuf;
  if (!ok) { c.rop = 0; st.malformed++; sendErrTo(i, op, E_MALFORMED); return false; }
  c.rpart = p[0]; memcpy(c.rbuf + c.rlen, p + 1, len - 1); c.rlen += len - 1;
  return true;
}

void onHello(int i, const uint8_t* p, uint8_t len) {
  Link& c = L[i];
  if (!chunk(i, OP_HELLO, p, len)) return;
  constexpr uint8_t N = owners::CID_LEN + 16;
  if (c.rlen < N) return;                                         // falta la parte 1
  c.rop = 0;
  if (c.rlen > N) { st.malformed++; sendErrTo(i, OP_HELLO, E_MALFORMED); return; }
  int s = owners::find(c.rbuf);
  if (s < 0) { c.st = S_NEW; st.authFails++; sendErrTo(i, OP_HELLO, E_NOT_OWNER); return; }
  memcpy(c.cid, c.rbuf, owners::CID_LEN); memcpy(c.nc, c.rbuf + owners::CID_LEN, 16);
  esp_fill_random(c.nd, 16);
  c.owner = s; c.st = S_CHAL;
  uint8_t b[3 + 16] = {EV_CHALLENGE, 17, 0};
  memcpy(b + 3, c.nd, 16);
  notifyTo(i, b, sizeof b);
}

// mac = HMAC-SHA256(K, etiqueta || dongle_id || client_id || nonce_c || nonce_d)[..16]
bool authMac(const uint8_t* k, const char* tag, const Link& c, uint8_t out[32]) {
  const uint8_t* part[5] = {(const uint8_t*)tag, owners::dongleId(), c.cid, c.nc, c.nd};
  const size_t len[5] = {strlen(tag), owners::ID_LEN, owners::CID_LEN, 16, 16};
  return owners::hmac(k, owners::KEY_LEN, part, len, 5, out);
}

// true = autenticada (el resto de esa escritura, en claro, se descarta)
bool onAuth(int i, const uint8_t* p, uint8_t len) {
  Link& c = L[i];
  if (len == 17 && p[0] == 0) { p++; len--; }                     // tambien como un trozo [parte 0][16 B]
  if (len != 16) { st.malformed++; sendErrTo(i, OP_AUTH, E_MALFORMED); return false; }
  owners::Owner o;
  bool fail = c.st != S_CHAL;
  if (!fail && (!owners::get(c.owner, &o) || memcmp(o.cid, c.cid, owners::CID_LEN))) {   // borrado entre HELLO y AUTH
    c.st = S_NEW; sendErrTo(i, OP_AUTH, E_NOT_OWNER); return false;
  }
  uint8_t mc[32], md[32], keys[32], salt[32];
  if (!fail) fail = !authMac(o.key, "rk-auth-c", c, mc) || !owners::ctEqual(mc, p, 16);
  if (!fail) {
    memcpy(salt, c.nc, 16); memcpy(salt + 16, c.nd, 16);
    fail = !authMac(o.key, "rk-auth-d", c, md) || !owners::hkdf(o.key, owners::KEY_LEN, salt, 32, "riotkvm session v1", keys, 32) ||
           !owners::ccmKey(keys, &c.kcd) || !owners::ccmKey(keys + 16, &c.kdc);
  }
  owners::wipe(keys, sizeof keys); owners::wipe(&o, sizeof o); owners::wipe(salt, sizeof salt);   // memset aqui lo quitaria el optimizador
  if (fail) {   // el reto es de un solo uso: hace falta otro HELLO
    freeKeys(c); c.st = S_NEW; memset(c.nd, 0, sizeof c.nd); st.authFails++;
    sendErrTo(i, OP_AUTH, E_AUTH); sendNeedAuth(i); return false;
  }
  uint8_t fl = 0;
  if (authL >= 0 && authL != i) {   // un propietario que se autentica desplaza al anterior
    int old = authL;
    kill(old); freeKeys(L[old]); L[old].st = S_DEAD; authL = -1; st.displaced++; fl |= 1;
  }
  uint8_t b[2 + 16 + 1] = {EV_AUTHED, 17};
  memcpy(b + 2, md, 16); b[18] = fl;
  notifyTo(i, b, 19);                                             // AUTHED aun en claro; lo siguiente ya va cifrado
  c.st = S_AUTH; c.rx = c.tx = 0; authL = i; cur = c.h; st.auths++;
  kvmhid::releaseAllQueued(); g_cliRelease = false;                // cliente nuevo: soltar lo del anterior, detras de lo pendiente
  g_mtu = c.mtu; g_connAt = c.at; g_updTries = 0; histN = 0; readConn(c.h);
  stateForce = true;
  return true;
}

void onPair(int i, const uint8_t* p, uint8_t len) {
  Link& c = L[i];
  if (len >= 1 && p[0] == 0 && !owners::pairing()) { c.rop = 0; sendErrTo(i, OP_PAIR, E_NOT_PAIRING); return; }
  if (!chunk(i, OP_PAIR, p, len)) return;
  constexpr uint8_t H = owners::CID_LEN + owners::PUB_LEN + 1;     // client_id, pub_c, nlen
  if (c.rlen < H || c.rlen < H + c.rbuf[H - 1]) return;           // faltan trozos
  c.rop = 0;
  uint8_t nl = c.rbuf[H - 1];
  if (c.rlen > H + nl) { st.malformed++; sendErrTo(i, OP_PAIR, E_MALFORMED); return; }
  uint8_t pub[owners::PUB_LEN];
  owners::PairRes r = owners::pair(c.rbuf, c.rbuf + owners::CID_LEN, c.rbuf + H, nl, pub, true);
  if (r != owners::P_OK) {
    sendErrTo(i, OP_PAIR, r == owners::P_NOT_PAIRING ? E_NOT_PAIRING : r == owners::P_FULL ? E_FULL : r == owners::P_RANGE ? E_RANGE : E_BUSY);
    return;
  }
  for (uint8_t part = 0; part < 2; part++) {                       // pub_d en 2 trozos de 16 B
    uint8_t b[3 + 16] = {EV_PAIR_OK, 17, part};
    memcpy(b + 3, pub + 16 * part, 16);
    notifyTo(i, b, sizeof b);
  }
  c.deadline = millis() + AUTH_MS;                                 // otros 5 s para HELLO/AUTH en la misma conexion
}

void preAuth(int i, const uint8_t* d, size_t n) {
  size_t k = 0;
  while (k < n) {
    if (k + 2 > n) { st.malformed++; sendErrTo(i, 0, E_MALFORMED); return; }
    uint8_t op = d[k], len = d[k + 1];
    if (k + 2 + len > n) { st.malformed++; sendErrTo(i, op, E_MALFORMED); return; }
    const uint8_t* p = d + k + 2;
    k += 2 + len;
    switch (op) {
      case OP_HELLO: onHello(i, p, len); break;
      case OP_AUTH: if (onAuth(i, p, len)) return; break;
      case OP_PAIR: onPair(i, p, len); break;
      default: st.unauth++; sendErrTo(i, op, E_AUTH); sendNeedAuth(i); return;   // se descarta el resto de la escritura
    }
  }
}

uint8_t secFlags() { return owners::flags() | (cur != NONE ? 2 : 0); }

// ---- GATT ----
int linkOf(uint16_t h) { for (int i = 0; i < MAXC; i++) if (L[i].h == h) return i; return -1; }
// CMD: solo se copia a la cola (tarea NimBLE); loop() lo descifra y lo ejecuta
int onCmdWrite(uint16_t conn, struct ble_gatt_access_ctxt* ctxt) {
    int li = linkOf(conn);
    if (li < 0) return BLE_ATT_ERR_UNLIKELY;
    Item it;
    it.t = esp_timer_get_time(); it.li = (uint8_t)li; it.gen = L[li].gen;
    uint16_t len = OS_MBUF_PKTLEN(ctxt->om);
    if (len > MAXW) len = MAXW;
    uint16_t got = 0;
    if (ble_hs_mbuf_to_flat(ctxt->om, it.d, len, &got) != 0) return BLE_ATT_ERR_UNLIKELY;
    it.len = (uint8_t)got;
    st.writes++;
    // Cola llena = el host USB va mas lento que el cliente: se espera (la respuesta ATT se retrasa y el cliente se frena
    // solo). Si aun asi no cabe se AVISA con ERR BUSY; antes la escritura entera se perdia en silencio.
    if (xQueueSend(q, &it, pdMS_TO_TICKS(600)) != pdTRUE) { st.dropped++; lostWrite = true; if (loopT) xTaskNotifyGive(loopT); }
    else if (loopT) xTaskNotifyGive(loopT);
    return 0;
}

// INFO (legible sin autenticar)
int onInfoRead(struct ble_gatt_access_ctxt* ctxt) {
    uint16_t caps = 0x01 | 0x02 | 0x04 | 0x08 | 0x10 | 0x20 | 0x40 | 0x80 | 0x100 | 0x200 | 0x400;   // bit6 SET_LED, bit7 SET_NAME, bit8 SYNC, bit9 GET_STATS, bit10 CAP_SEC
    ledcfg::Cfg l = ledcfg::get();
    char nm[devname::MAX_LEN + 1]; devname::get(nm, sizeof nm);
    size_t nl = strlen(nm);
    uint8_t b[14 + devname::MAX_LEN + owners::ID_LEN + 1] = {PROTO_VER, FW_MAJOR, FW_MINOR, kvmmode::current(), (uint8_t)caps, (uint8_t)(caps >> 8), FW_PATCH, 0,
                                        l.mode, l.r, l.g, l.b, l.bright, (uint8_t)nl};
    memcpy(b + 14, nm, nl);
    memcpy(b + 14 + nl, owners::dongleId(), owners::ID_LEN);       // proto 2: dongle_id y sec_flags al final
    b[14 + nl + owners::ID_LEN] = secFlags();
    return os_mbuf_append(ctxt->om, b, 14 + nl + owners::ID_LEN + 1) == 0 ? 0 : BLE_ATT_ERR_INSUFFICIENT_RES;
}

int chrAccess(uint16_t conn, uint16_t, struct ble_gatt_access_ctxt* ctxt, void* arg) {
  intptr_t which = (intptr_t)arg;
  if (which == 2 && ctxt->op == BLE_GATT_ACCESS_OP_WRITE_CHR) return onCmdWrite(conn, ctxt);
  if (which == 4 && ctxt->op == BLE_GATT_ACCESS_OP_READ_CHR) return onInfoRead(ctxt);
  return BLE_ATT_ERR_UNLIKELY;
}

struct ble_gatt_chr_def chrs[4];
struct ble_gatt_svc_def svcs[2];

void advStart();

int gapEvent(struct ble_gap_event* ev, void*) {
  switch (ev->type) {
    case BLE_GAP_EVENT_CONNECT:
      if (ev->connect.status == 0) {
        // Desde proto 2 conectar NO desplaza a nadie: solo autenticarse (onAuth). Hasta MAXC conexiones a la vez.
        uint16_t h = ev->connect.conn_handle; int i = linkOf(NONE);
        st.connects++;
        if (i < 0) { ble_gap_terminate(h, BLE_ERR_CONN_LIMIT); break; }   // no deberia pasar (MAX_CONNECTIONS = MAXC)
        L[i].at = millis(); L[i].mtu = 23; L[i].sub = false; L[i].subNew = false; L[i].gen++; L[i].h = h;
        requestParams(h, false);   // sin set_data_len: los comandos caben en una PDU de 27 B
        if (loopT) xTaskNotifyGive(loopT);
      }
      advStart();  // seguir anunciando (tambien con clientes) para que otro propietario pueda desplazar al actual
      break;
    case BLE_GAP_EVENT_DISCONNECT: {
      uint16_t h = ev->disconnect.conn.conn_handle; int i = linkOf(h);
      if (i >= 0) { L[i].sub = false; L[i].h = NONE; }
      if (h == cur) { cur = NONE; g_cliRelease = true; }   // se fue el autenticado: soltar DETRAS de lo ya recibido
      if (loopT) xTaskNotifyGive(loopT);
      advStart();
      break; }
    case BLE_GAP_EVENT_SUBSCRIBE:
      if (ev->subscribe.attr_handle == evtHandle) {
        int i = linkOf(ev->subscribe.conn_handle);
        if (i >= 0) { L[i].sub = ev->subscribe.cur_notify; if (L[i].sub) L[i].subNew = true; if (loopT) xTaskNotifyGive(loopT); }   // loop(): STATE o NEED_AUTH
        if (ev->subscribe.conn_handle == cur && g_itvl > wantMax()) requestParams(cur);
      }
      break;
    case BLE_GAP_EVENT_CONN_UPDATE:
      if (ev->conn_update.conn_handle == cur) { readConn(cur); g_updEvents++; Hv& h = hist[histN++ & 7]; h.ms = millis() - g_connAt; h.itvl = g_itvl; h.st = (uint8_t)ev->conn_update.status; }
      break;
    case BLE_GAP_EVENT_MTU: {
      int i = linkOf(ev->mtu.conn_handle);
      if (i >= 0) L[i].mtu = ev->mtu.value;
      if (ev->mtu.conn_handle == cur) g_mtu = ev->mtu.value;
      break; }
    case BLE_GAP_EVENT_ADV_COMPLETE:
      advStart(); break;
    case BLE_GAP_EVENT_REPEAT_PAIRING:   // sin bonding BLE (la seguridad va por encima: PROPIEDAD.md)
      return BLE_GAP_REPEAT_PAIRING_RETRY;
    default: break;
  }
  return 0;
}

// La libreria precompilada trae NimBLE con anuncio extendido (EXT_ADV): ble_gap_adv_start() devuelve ENOTSUPP,
// asi que se usa la instancia 0 con PDU legacy (ADV_IND + SCAN_RSP), visible para cualquier central BLE 4.x.
// Reparto de los 31 B de cada PDU legacy:
//   ADV:      flags (3) + UUID de servicio de 128 bit (18) = 21. El cliente filtra por UUID: no se mueve de aqui.
//   SCAN_RSP: manufacturer data (2 + 13 = 15) + nombre (2 + hasta 14). Con un nombre de 15..20 caracteres se anuncia
//             recortado a 14 como «nombre abreviado» (el GAP y el INFO llevan el nombre entero).
// (El manufacturer data no cabe en el ADV junto al UUID y los flags: 21 + 15 = 36 > 31.)
uint8_t advShownFlags = 0xFF;
void advStart() {
  static bool configured = false;
  static bool curSlow = false;
  static uint32_t curName = 0xFFFFFFFF;
  static uint8_t curFlags = 0xFF;
  if (advMx) xSemaphoreTakeRecursive(advMx, portMAX_DELAY);
  bool wantSlow = g_slowAdv && cur != NONE;
  uint32_t ng = devname::gen();
  uint8_t fl = secFlags();
  if (!configured || curSlow != wantSlow || curName != ng || curFlags != fl) {
    if (configured) ble_gap_ext_adv_stop(0);
    configured = false;
    struct ble_gap_ext_adv_params p = {};
    p.connectable = 1; p.scannable = 1; p.legacy_pdu = 1;
    p.own_addr_type = ownType;
    p.primary_phy = BLE_HCI_LE_PHY_1M; p.secondary_phy = BLE_HCI_LE_PHY_1M;
    if (wantSlow) { p.itvl_min = BLE_GAP_ADV_ITVL_MS(400); p.itvl_max = BLE_GAP_ADV_ITVL_MS(500); }
    else { p.itvl_min = BLE_GAP_ADV_ITVL_MS(30); p.itvl_max = BLE_GAP_ADV_ITVL_MS(50); }
    p.channel_map = 0; p.sid = 0; p.tx_power = 127;
    dAdv = ble_gap_ext_adv_configure(0, &p, nullptr, gapEvent, nullptr);
    if (dAdv == 0) {
      struct ble_hs_adv_fields f = {};
      f.flags = BLE_HS_ADV_F_DISC_GEN | BLE_HS_ADV_F_BREDR_UNSUP;
      f.uuids128 = (ble_uuid128_t*)&uSvc; f.num_uuids128 = 1; f.uuids128_is_complete = 1;
      struct os_mbuf* d = os_msys_get_pkthdr(0, 0);
      if (d && ble_hs_adv_set_fields_mbuf(&f, d) == 0 && (dAdv = ble_gap_ext_adv_set_data(0, d)) == 0) {
        struct ble_hs_adv_fields r = {};
        // manufacturer data: company 0xFFFF (pruebas), 'R','K', ver 2, flags, dongle_id
        uint8_t mfg[2 + 2 + 1 + 1 + owners::ID_LEN] = {0xFF, 0xFF, 'R', 'K', 2, fl};
        memcpy(mfg + 6, owners::dongleId(), owners::ID_LEN);
        r.mfg_data = mfg; r.mfg_data_len = sizeof mfg;
        char name[devname::MAX_LEN + 1]; devname::get(name, sizeof name);
        size_t nl = strlen(name); constexpr size_t NMAX = 31 - (2 + sizeof mfg) - 2;   // 14
        r.name = (const uint8_t*)name; r.name_len = nl > NMAX ? NMAX : nl; r.name_is_complete = nl <= NMAX;
        struct os_mbuf* m = os_msys_get_pkthdr(0, 0);
        if (m && ble_hs_adv_set_fields_mbuf(&r, m) == 0 && (dAdv = ble_gap_ext_adv_rsp_set_data(0, m)) == 0) {
          configured = true; curSlow = wantSlow; curName = ng; curFlags = fl;
        }
      }
    }
  }
  advShownFlags = curFlags;
  if (configured) dAdv = ble_gap_ext_adv_start(0, 0, 0);   // EALREADY(2) si ya anuncia: ignorar
  if (advMx) xSemaphoreGiveRecursive(advMx);
}

void onSync() {
  dSync++; rtcStage = 6;
  ble_hs_id_infer_auto(0, &ownType);
  advStart();
}

void hostTask(void*) { nimble_port_run(); nimble_port_freertos_deinit(); }

}  // namespace

static void beginImpl();
static void initTask(void*) { beginImpl(); vTaskDelete(nullptr); }
void begin(TaskHandle_t loopTask) {
  loopT = loopTask;
  xTaskCreatePinnedToCore(initTask, "bleinit", 8192, nullptr, 5, nullptr, 0);   // el controlador BT esta fijado al nucleo 0
}

static void beginImpl() {
  rtcStage = 1;
  q = xQueueCreate(16, sizeof(Item));
  advMx = xSemaphoreCreateRecursiveMutex();
  chrs[0] = {}; chrs[0].uuid = &uCmd.u; chrs[0].access_cb = chrAccess; chrs[0].arg = (void*)2;
  chrs[0].flags = BLE_GATT_CHR_F_WRITE_NO_RSP | BLE_GATT_CHR_F_WRITE;
  chrs[1] = {}; chrs[1].uuid = &uEvt.u; chrs[1].access_cb = chrAccess; chrs[1].arg = (void*)3;
  chrs[1].flags = BLE_GATT_CHR_F_NOTIFY; chrs[1].val_handle = &evtHandle;
  chrs[2] = {}; chrs[2].uuid = &uInfo.u; chrs[2].access_cb = chrAccess; chrs[2].arg = (void*)4;
  chrs[2].flags = BLE_GATT_CHR_F_READ;
  chrs[3] = {};
  svcs[0] = {}; svcs[0].type = BLE_GATT_SVC_TYPE_PRIMARY; svcs[0].uuid = &uSvc.u; svcs[0].characteristics = chrs;
  svcs[1] = {};
  dInit = nimble_port_init();
  rtcStage = 2;
  if (dInit != ESP_OK) return;
  ble_hs_cfg.sync_cb = onSync;
  ble_hs_cfg.sm_io_cap = BLE_HS_IO_NO_INPUT_OUTPUT;  // sin SMP de BLE: la autenticacion y el cifrado van en la capa propia
  ble_hs_cfg.sm_bonding = 0; ble_hs_cfg.sm_mitm = 0; ble_hs_cfg.sm_sc = 0;
  ble_svc_gap_init(); ble_svc_gatt_init();
  char nm[devname::MAX_LEN + 1]; devname::get(nm, sizeof nm);
  ble_svc_gap_device_name_set(nm);
  rtcStage = 3;
  ble_att_set_preferred_mtu(247);
  dCount = ble_gatts_count_cfg(svcs);
  dAdd = ble_gatts_add_svcs(svcs);
  rtcStage = 4;
  nimble_port_freertos_init(hostTask);
  rtcStage = 5;
}

namespace {
// Windows concede 7,5 ms a ratos y rechaza (HCI 59) o revierte: insistir pronto y luego mas espaciado
void serviceParams() {
  if (cur == NONE || g_itvl <= wantMax()) return;
  // el intento FALLBACK_TRIES (ya pidiendo 15 ms) sale a los 500 ms, no tras los 10 s de espera: si no, macOS se quedaba
  // ~15 s en 30 ms tras cada conexion
  uint32_t now = millis(), gap = g_updTries < 3 ? 200 : g_updTries <= FALLBACK_TRIES ? 500 : 10000;
  if (now - g_updAt >= gap) { requestParams(cur); readConn(cur); }
}

// escrituras en cola: la sesion autenticada descifra y ejecuta; las demas, solo HELLO/AUTH/PAIR
void serviceQueue() {
  Item it;
  while (xQueueReceive(q, &it, 0) == pdTRUE) {
    Link& c = L[it.li];
    if ((int32_t)(it.gen - c.seen) < 0) continue;      // de una conexion anterior de este hueco
    if (it.gen != c.seen) resetLink(it.li, it.gen);     // primer dato de una conexion nueva
    if (c.st == S_DEAD) continue;                       // desplazada o rota: lo suyo ya no se ejecuta
    exL = it.li;
    if (c.st == S_AUTH) {
      // Sesion: la escritura es UN bloque AES-128-CCM. Lo que el cliente autenticado escribio antes de desconectarse se
      // ejecuta (se acepto con respuesta ATT); lo de un cliente DESPLAZADO (S_DEAD), no.
      uint8_t pt[MAXW];
      if (it.len < owners::TAG_LEN || !owners::ccmOpen(c.kcd, 0, c.rx, it.d, it.len, pt)) {
        st.badBlocks++; kill(it.li); freeKeys(c); c.st = S_DEAD;   // no descifra: cortar (el cliente reconecta y se autentica)
        if (authL == it.li) { authL = -1; cur = NONE; g_cliRelease = true; }
        continue;
      }
      c.rx++;
      kvmhid::setRx(it.t); kvmhid::markExec();
      execute(pt, it.len - owners::TAG_LEN);
      kvmhid::setRx(0);
    } else preAuth(it.li, it.d, it.len);               // nunca llega al HID
  }
  exL = authL;
}

// huecos: conexiones nuevas sin datos, cortes, plazo de autenticacion, propietario borrado, NEED_AUTH al suscribirse
void serviceLinks() {
  static uint32_t ownGen = owners::gen();
  bool ownChanged = owners::gen() != ownGen; ownGen = owners::gen();
  bool empty = uxQueueMessagesWaiting(q) == 0;
  uint32_t now = millis();
  for (int i = 0; i < MAXC; i++) {
    Link& c = L[i];
    uint16_t h = c.h;
    if (h != NONE && c.gen != c.seen && empty) resetLink(i, c.gen);
    if (h == NONE) {
      if (empty && (c.st != S_NEW || c.kcd || c.kdc)) { freeKeys(c); c.st = S_NEW; if (authL == i) authL = -1; }
      continue;
    }
    if (c.gen != c.seen) continue;
    if (c.st != S_AUTH && (int32_t)(now - c.deadline) >= 0) kill(i);   // 5 s sin autenticarse
    if (c.st == S_AUTH && ownChanged && owners::find(c.cid) < 0) {   // su propietario se ha borrado: cortar y no ejecutar
      kill(i); freeKeys(c); c.st = S_DEAD;                              // nada mas de esa sesion (lo que quede en cola)
      if (authL == i) { authL = -1; cur = NONE; kvmhid::releaseAllQueued(); }
    }
    if (c.subNew) { c.subNew = false; if (c.st == S_AUTH) stateForce = true; else if (c.st != S_DEAD) sendNeedAuth(i); }
  }
  if (authL >= 0 && L[authL].st != S_AUTH) authL = -1;
  if (authL < 0 && cur != NONE) cur = NONE;
  exL = authL;
}

// anuncio: re-anunciar si cambian los flags (emparejamiento, en uso, tiene propietarios)
void serviceAdv() {
  static uint8_t tried = 0xFF;
  uint8_t fl = secFlags();
  if (dSync > 0 && fl != advShownFlags && fl != tried) { tried = fl; advStart(); }
  if (fl == advShownFlags) tried = 0xFF;
}

// STATE al cliente autenticado cuando cambia (como mucho cada 20 ms) o se fuerza (autenticado, suscrito)
void serviceState() {
  uint8_t s[3]; stateBytes(s);
  bool changed = memcmp(s, lastState, 3) != 0;
  if (stateForce || (changed && millis() - lastStateMs >= 20)) {
    stateForce = false;
    if (authL >= 0) sendState(); else memcpy(lastState, s, 3);
  }
}
}  // namespace

void service() {
  if (!q) return;
  serviceParams();
  serviceQueue();
  if (g_cliRelease) { g_cliRelease = false; kvmhid::releaseAllQueued(); }
  if (lostWrite) { lostWrite = false; sendErr(0, E_BUSY); }
  serviceLinks();
  serviceAdv();
  serviceSync();
  serviceState();
}

int paramDiag(char* b, size_t n) {
  int k = 0; char hb[120] = ""; uint8_t cnt = histN;
  for (uint8_t i = cnt > 8 ? cnt - 8 : 0; i < cnt && k < 100; i++) k += snprintf(hb + k, sizeof hb - k, " %lu:%.1f/%u", (unsigned long)hist[i & 7].ms, hist[i & 7].itvl * 1.25, hist[i & 7].st);
  return snprintf(b, n, "hist(ms:itvl/st)=%s itvl_ms=%.2f lat=%u want_ms=%.2f upd_rc=%d upd_tries=%lu upd_events=%lu slow_adv=%d", hb, itvlUnits() * 1.25, (unsigned)g_lat, g_wantItvl * 1.25, (int)g_updRc,
                  (unsigned long)g_updTries, (unsigned long)g_updEvents, g_slowAdv ? 1 : 0);
}
void nameChanged() {   // desde loop(): nombre GAP nuevo y re-anuncio (advStart ve el gen nuevo y reconfigura el scan response)
  if (dSync <= 0) return;   // BLE sin arrancar: el nombre se toma al arrancar
  char nm[devname::MAX_LEN + 1]; devname::get(nm, sizeof nm);
  ble_svc_gap_device_name_set(nm);
  ble_gap_ext_adv_stop(0); advStart();
}
void setSlowAdv(bool on) { g_slowAdv = on; if (cur != NONE) ble_gap_ext_adv_stop(0); advStart(); }
void setWantItvl(uint16_t u, uint16_t mx) { g_wantItvl = u; g_wantMax = mx; g_updTries = 0; if (cur != NONE) requestParams(cur); }
int diag(char* b, size_t n) { return snprintf(b, n, "stage=%d init=%d count=%d add=%d sync=%d adv=%d", rtcStage, dInit, dCount, dAdd, (int)dSync, dAdv); }
void kick() { for (int i = 0; i < MAXC; i++) { uint16_t h = L[i].h; if (h != NONE) ble_gap_terminate(h, BLE_ERR_REM_USER_CONN_TERM); } }
bool connected() { return cur != NONE; }
int conns() { int n = 0; for (int i = 0; i < MAXC; i++) n += L[i].h != NONE; return n; }
void secChanged() { if (loopT) xTaskNotifyGive(loopT); }   // service() re-anuncia y corta sesiones de propietarios borrados
uint16_t mtu() { return cur == NONE ? 23 : g_mtu; }
uint16_t itvlUnits() { return cur == NONE ? 0 : g_itvl; }
const Stats& stats() { return st; }
void resetStats() { st = Stats{}; }

}  // namespace blelink
