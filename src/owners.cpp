#include "owners.h"
#include "ble_link.h"
#include <Preferences.h>
#include "esp_mac.h"
#include "esp_random.h"

namespace owners {
namespace {
// NVS: espacio "owners", una clave por slot ("o0".."o3") con {cid 8, K 32, nlen 1, nombre 24}: cambiar un propietario
// solo reescribe su registro.
struct Rec { uint8_t cid[CID_LEN]; uint8_t key[KEY_LEN]; uint8_t nlen; char name[MAX_NAME]; } __attribute__((packed));
const char* NS = "owners";

Owner own[MAX]; bool used[MAX] = {};
portMUX_TYPE mux = portMUX_INITIALIZER_UNLOCKED;   // own[]/used[] los lee tambien la UI (nombres)
uint8_t did[ID_LEN] = {};
volatile int nOwn = 0;
volatile uint32_t g = 0;
volatile bool winOpen = false; volatile uint32_t winUntil = 0;
volatile int noticeKind = 0; volatile uint32_t noticeAt = 0; char noticeName[MAX_NAME + 1] = "";

void key(int s, char* k) { k[0] = 'o'; k[1] = '0' + s; k[2] = 0; }
void recount() { int n = 0; for (int i = 0; i < MAX; i++) n += used[i]; nOwn = n; }
void save(int s) {
  Preferences p;
  if (!p.begin(NS, false)) return;
  char k[3]; key(s, k);
  if (!used[s]) p.remove(k);
  else {
    Rec r = {}; memcpy(r.cid, own[s].cid, CID_LEN); memcpy(r.key, own[s].key, KEY_LEN);
    r.nlen = own[s].nlen; memcpy(r.name, own[s].name, own[s].nlen);
    p.putBytes(k, &r, sizeof r);
  }
  p.end();
}
}  // namespace

void wipe(void* p, size_t n) { volatile uint8_t* v = (volatile uint8_t*)p; while (n--) *v++ = 0; }

void hex(const uint8_t* b, size_t n, char* out) {
  static const char H[] = "0123456789abcdef";
  for (size_t i = 0; i < n; i++) { out[2 * i] = H[b[i] >> 4]; out[2 * i + 1] = H[b[i] & 15]; }
  out[2 * n] = 0;
}

void load() {
  psa_crypto_init();   // idempotente
  uint8_t mac[6] = {}; esp_efuse_mac_get_default(mac);
  uint8_t in[14 + 6]; memcpy(in, "riotkvm-dongle", 14); memcpy(in + 14, mac, 6);
  uint8_t h[32]; size_t hl = 0;
  if (psa_hash_compute(PSA_ALG_SHA_256, in, sizeof in, h, sizeof h, &hl) == PSA_SUCCESS) memcpy(did, h, ID_LEN);
  Preferences p;
  if (p.begin(NS, true)) {
    for (int s = 0; s < MAX; s++) {
      char k[3]; key(s, k); Rec r;
      if (!p.isKey(k) || p.getBytesLength(k) != sizeof r || p.getBytes(k, &r, sizeof r) != sizeof r) continue;
      if (r.nlen < 1 || r.nlen > MAX_NAME) continue;
      memcpy(own[s].cid, r.cid, CID_LEN); memcpy(own[s].key, r.key, KEY_LEN);
      own[s].nlen = r.nlen; memcpy(own[s].name, r.name, r.nlen); own[s].name[r.nlen] = 0;
      used[s] = true;
    }
    p.end();
  }
  recount();
}

const uint8_t* dongleId() { return did; }
int count() { return nOwn; }
uint32_t gen() { return g; }
bool get(int s, Owner* o) {
  if (s < 0 || s >= MAX) return false;
  portENTER_CRITICAL(&mux);
  bool u = used[s]; if (u && o) *o = own[s];
  portEXIT_CRITICAL(&mux);
  return u;
}
int find(const uint8_t* cid) {
  for (int s = 0; s < MAX; s++) if (used[s] && !memcmp(own[s].cid, cid, CID_LEN)) return s;
  return -1;
}

bool pairingAuto() { return nOwn == 0; }
uint32_t pairingLeftMs() {
  if (!winOpen || nOwn == 0) return 0;
  int32_t left = (int32_t)(winUntil - millis());
  return left > 0 ? (uint32_t)left : 0;
}
bool pairing() { return nOwn == 0 || pairingLeftMs() > 0; }
void openPairing() { winUntil = millis() + PAIR_MS; winOpen = true; g++; blelink::secChanged(); }
void closePairing() { if (winOpen) { winOpen = false; g++; blelink::secChanged(); } }
void service() { if (winOpen && pairingLeftMs() == 0) closePairing(); }
uint8_t flags() { return (pairing() ? 1 : 0) | (nOwn ? 4 : 0); }

bool validName(const uint8_t* s, size_t n) {
  if (n < 1 || n > MAX_NAME) return false;
  for (size_t i = 0; i < n; i++) if (s[i] < 0x20 || s[i] == 0x7F) return false;
  return true;
}

PairRes pair(const uint8_t* cid, const uint8_t* pubC, const uint8_t* name, size_t nlen, uint8_t* pubD, bool checkWindow) {
  if (checkWindow && !pairing()) return P_NOT_PAIRING;
  if (!validName(name, nlen)) return P_RANGE;
  int s = find(cid);
  if (s < 0) for (int i = 0; i < MAX; i++) if (!used[i]) { s = i; break; }
  if (s < 0) return P_FULL;
  // par X25519 efimero del dongle (no se guarda la privada)
  psa_key_attributes_t a = PSA_KEY_ATTRIBUTES_INIT;
  psa_set_key_type(&a, PSA_KEY_TYPE_ECC_KEY_PAIR(PSA_ECC_FAMILY_MONTGOMERY));
  psa_set_key_bits(&a, 255);
  psa_set_key_usage_flags(&a, PSA_KEY_USAGE_DERIVE);
  psa_set_key_algorithm(&a, PSA_ALG_ECDH);
  psa_key_id_t priv = 0;
  if (psa_generate_key(&a, &priv) != PSA_SUCCESS) return P_CRYPTO;
  size_t pl = 0, sl = 0; uint8_t shared[32];
  bool ok = psa_export_public_key(priv, pubD, PUB_LEN, &pl) == PSA_SUCCESS && pl == PUB_LEN &&
            psa_raw_key_agreement(PSA_ALG_ECDH, priv, pubC, PUB_LEN, shared, sizeof shared, &sl) == PSA_SUCCESS && sl == 32;
  psa_destroy_key(priv);
  if (ok) { uint8_t z = 0; for (int i = 0; i < 32; i++) z |= shared[i]; ok = z != 0; }   // punto de orden bajo: secreto nulo
  uint8_t salt[ID_LEN + CID_LEN]; memcpy(salt, did, ID_LEN); memcpy(salt + ID_LEN, cid, CID_LEN);
  Owner o = {};
  if (ok) ok = hkdf(shared, 32, salt, sizeof salt, "riotkvm owner v1", o.key, KEY_LEN);
  wipe(shared, sizeof shared);
  if (!ok) { wipe(&o, sizeof o); return P_CRYPTO; }
  memcpy(o.cid, cid, CID_LEN); o.nlen = nlen; memcpy(o.name, name, nlen); o.name[nlen] = 0;
  portENTER_CRITICAL(&mux);
  own[s] = o; used[s] = true;
  strlcpy(noticeName, o.name, sizeof noticeName); noticeKind = 1; noticeAt = millis();
  portEXIT_CRITICAL(&mux);
  wipe(&o, sizeof o);
  recount(); save(s);
  winOpen = false;   // emparejar cierra la ventana
  g++; blelink::secChanged();
  return P_OK;
}

bool forget(int s) {
  if (s < 0 || s >= MAX || !used[s]) return false;
  portENTER_CRITICAL(&mux);
  used[s] = false; wipe(&own[s], sizeof own[s]);
  portEXIT_CRITICAL(&mux);
  recount(); save(s);
  g++; blelink::secChanged();
  return true;
}
void forgetAll() {
  portENTER_CRITICAL(&mux);
  for (int s = 0; s < MAX; s++) { used[s] = false; wipe(&own[s], sizeof own[s]); }
  noticeKind = 2; noticeAt = millis();
  portEXIT_CRITICAL(&mux);
  recount();
  Preferences p; if (p.begin(NS, false)) { p.clear(); p.end(); }
  winOpen = false; g++; blelink::secChanged();
}

int notice(char* name, size_t n) {
  if (!noticeKind || millis() - noticeAt >= NOTICE_MS) return 0;
  portENTER_CRITICAL(&mux);
  int k = noticeKind; if (name && n) strlcpy(name, noticeName, n);
  portEXIT_CRITICAL(&mux);
  return k;
}

// ---- criptografia ----
bool hmac(const uint8_t* k, size_t klen, const uint8_t* const* part, const size_t* plen, int n, uint8_t out[32]) {
  psa_key_attributes_t a = PSA_KEY_ATTRIBUTES_INIT;
  psa_set_key_type(&a, PSA_KEY_TYPE_HMAC);
  psa_set_key_usage_flags(&a, PSA_KEY_USAGE_SIGN_MESSAGE);
  psa_set_key_algorithm(&a, PSA_ALG_HMAC(PSA_ALG_SHA_256));
  psa_key_id_t id = 0;
  if (psa_import_key(&a, k, klen, &id) != PSA_SUCCESS) return false;
  psa_mac_operation_t op = PSA_MAC_OPERATION_INIT;
  bool ok = psa_mac_sign_setup(&op, id, PSA_ALG_HMAC(PSA_ALG_SHA_256)) == PSA_SUCCESS;
  for (int i = 0; ok && i < n; i++) ok = psa_mac_update(&op, part[i], plen[i]) == PSA_SUCCESS;
  size_t ol = 0;
  if (ok) ok = psa_mac_sign_finish(&op, out, 32, &ol) == PSA_SUCCESS && ol == 32;
  else psa_mac_abort(&op);
  psa_destroy_key(id);
  return ok;
}

bool hkdf(const uint8_t* ikm, size_t ikmLen, const uint8_t* salt, size_t saltLen, const char* info, uint8_t* out, size_t outLen) {
  psa_key_derivation_operation_t op = PSA_KEY_DERIVATION_OPERATION_INIT;
  bool ok = psa_key_derivation_setup(&op, PSA_ALG_HKDF(PSA_ALG_SHA_256)) == PSA_SUCCESS &&
            psa_key_derivation_input_bytes(&op, PSA_KEY_DERIVATION_INPUT_SALT, salt, saltLen) == PSA_SUCCESS &&
            psa_key_derivation_input_bytes(&op, PSA_KEY_DERIVATION_INPUT_SECRET, ikm, ikmLen) == PSA_SUCCESS &&
            psa_key_derivation_input_bytes(&op, PSA_KEY_DERIVATION_INPUT_INFO, (const uint8_t*)info, strlen(info)) == PSA_SUCCESS &&
            psa_key_derivation_output_bytes(&op, out, outLen) == PSA_SUCCESS;
  psa_key_derivation_abort(&op);
  return ok;
}

bool ctEqual(const uint8_t* a, const uint8_t* b, size_t n) { uint8_t d = 0; for (size_t i = 0; i < n; i++) d |= a[i] ^ b[i]; return d == 0; }

namespace {
constexpr psa_algorithm_t CCM8 = PSA_ALG_AEAD_WITH_SHORTENED_TAG(PSA_ALG_CCM, TAG_LEN);
void nonce(uint8_t* nb, uint8_t dir, uint64_t ctr) {
  nb[0] = dir; for (int i = 0; i < 8; i++) nb[1 + i] = (uint8_t)(ctr >> (8 * i));
  nb[9] = nb[10] = nb[11] = nb[12] = 0;
}
}
bool ccmKey(const uint8_t k[16], psa_key_id_t* id) {
  psa_key_attributes_t a = PSA_KEY_ATTRIBUTES_INIT;
  psa_set_key_type(&a, PSA_KEY_TYPE_AES);
  psa_set_key_bits(&a, 128);
  psa_set_key_usage_flags(&a, PSA_KEY_USAGE_ENCRYPT | PSA_KEY_USAGE_DECRYPT);
  psa_set_key_algorithm(&a, CCM8);
  *id = 0;
  return psa_import_key(&a, k, 16, id) == PSA_SUCCESS;
}
void ccmFree(psa_key_id_t* id) { if (*id) { psa_destroy_key(*id); *id = 0; } }
bool ccmSeal(psa_key_id_t id, uint8_t dir, uint64_t ctr, const uint8_t* in, size_t n, uint8_t* out) {
  uint8_t nb[13]; nonce(nb, dir, ctr); size_t ol = 0;
  return psa_aead_encrypt(id, CCM8, nb, sizeof nb, nullptr, 0, in, n, out, n + TAG_LEN, &ol) == PSA_SUCCESS && ol == n + TAG_LEN;
}
bool ccmOpen(psa_key_id_t id, uint8_t dir, uint64_t ctr, const uint8_t* in, size_t n, uint8_t* out) {
  if (n < TAG_LEN) return false;
  uint8_t nb[13]; nonce(nb, dir, ctr); size_t ol = 0;
  return psa_aead_decrypt(id, CCM8, nb, sizeof nb, nullptr, 0, in, n, out, n - TAG_LEN, &ol) == PSA_SUCCESS && ol == n - TAG_LEN;
}
}  // namespace owners
