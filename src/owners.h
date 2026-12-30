// Propietarios del dongle (docs/PROPIEDAD.md): hasta 4 equipos {client_id, clave K, nombre} en NVS, el dongle_id,
// el estado de emparejamiento y la criptografia comun de BLE y CDC (X25519, HKDF-SHA256, HMAC-SHA256, AES-128-CCM).
// Criptografia sobre PSA crypto: IDF 6 trae mbedtls 4 (TF-PSA-Crypto), donde mbedtls_ccm, mbedtls_hkdf, mbedtls_md y
// mbedtls_ecdh de la 3.x ya no son API publica.
// Todo lo que MODIFICA (pair, forget, openPairing, service) se llama desde loop(); lo de solo lectura (count, pairing,
// flags, notice) es seguro desde cualquier tarea (UI, NimBLE).
#pragma once
#include <Arduino.h>
#include <psa/crypto.h>

namespace owners {
constexpr int MAX = 4;
constexpr size_t CID_LEN = 8, KEY_LEN = 32, ID_LEN = 8, MAX_NAME = 24, PUB_LEN = 32;
constexpr uint32_t PAIR_MS = 60000;          // ventana de emparejamiento tras BOOT 2,5 s
constexpr uint32_t NOTICE_MS = 4000;         // «Emparejado: <nombre>» / «borrados» en pantalla
constexpr uint32_t BTN_PAIR_MS = 2500, BTN_WIPE_MS = 10000;   // BOOT mantenido: emparejar al soltar / borrar todo

struct Owner { uint8_t cid[CID_LEN]; uint8_t key[KEY_LEN]; uint8_t nlen; char name[MAX_NAME + 1]; };

void load();                                 // setup(): psa_crypto_init, dongle_id (MAC base de eFuse) y NVS
const uint8_t* dongleId();                   // 8 B = SHA-256("riotkvm-dongle" || MAC base)[..8]
void hex(const uint8_t* b, size_t n, char* out);   // minusculas; out >= 2n + 1
int count();
bool get(int slot, Owner* o);                // false = hueco libre
int find(const uint8_t* cid);                // slot del client_id o -1
uint32_t gen();                              // sube con cada cambio de propietarios o de emparejamiento

// Emparejamiento: automatico mientras no hay propietarios; si no, solo en la ventana de 60 s tras BOOT 2,5 s.
bool pairing();
bool pairingAuto();                          // sin propietarios
uint32_t pairingLeftMs();                    // ventana temporal restante (0 = cerrada o automatico)
void openPairing();
void service();                              // desde loop(): cierra la ventana al vencer
// bits del anuncio y de INFO: bit0 en emparejamiento, bit2 tiene propietarios (bit1 «en uso» lo pone ble_link)
uint8_t flags();

enum PairRes { P_OK, P_NOT_PAIRING, P_FULL, P_RANGE, P_CRYPTO };
// X25519 con un par nuevo del dongle, K = HKDF(...) y guarda {cid, K, nombre}. checkWindow = false por cable (CDC).
// Un cid ya propietario sustituye su clave. pubD (32 B) = clave publica del dongle para el cliente.
PairRes pair(const uint8_t* cid, const uint8_t* pubC, const uint8_t* name, size_t nlen, uint8_t* pubD, bool checkWindow);
bool validName(const uint8_t* s, size_t n);  // 1..24 bytes sin caracteres de control
bool forget(int slot);                       // false = slot fuera de rango o libre
void forgetAll();
int notice(char* name, size_t n);            // aviso reciente para la pantalla: 1 emparejado (+nombre), 2 borrados, 0 nada

// ---- criptografia (PSA) ----
// HMAC-SHA256 de la concatenacion de n trozos
bool hmac(const uint8_t* key, size_t klen, const uint8_t* const* part, const size_t* plen, int n, uint8_t out[32]);
bool hkdf(const uint8_t* ikm, size_t ikmLen, const uint8_t* salt, size_t saltLen, const char* info, uint8_t* out, size_t outLen);
bool ctEqual(const uint8_t* a, const uint8_t* b, size_t n);   // comparacion en tiempo constante
void wipe(void* p, size_t n);                // borra secretos (volatile: el compilador no puede quitarlo como un memset)
// AES-128-CCM, tag de 8 B, nonce = dir || contador u64 LE || 0 x 4, sin AAD
bool ccmKey(const uint8_t k[16], psa_key_id_t* id);
void ccmFree(psa_key_id_t* id);
bool ccmSeal(psa_key_id_t id, uint8_t dir, uint64_t ctr, const uint8_t* in, size_t n, uint8_t* out);   // out: n + 8
bool ccmOpen(psa_key_id_t id, uint8_t dir, uint64_t ctr, const uint8_t* in, size_t n, uint8_t* out);   // n >= 8; out: n - 8
constexpr size_t TAG_LEN = 8;
}  // namespace owners
