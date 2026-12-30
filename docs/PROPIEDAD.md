# Propiedad y cifrado del dongle (firmware 1.5.0, BLE proto 2) — CONTRATO

Objetivo: que solo los equipos que han emparejado un dongle puedan usarlo, que todo lo que viaja por BLE vaya cifrado
y autenticado, y que con varios dongles cerca no haya líos. Sin contraseñas: emparejar es tener el dongle en la mano.

## Decisiones (del usuario, 2026-12-30)

- Varios propietarios por dongle: hasta **4** (nombre del equipo + clave). Un 5.º -> ERR FULL.
- Modo emparejamiento:
  - **automático** mientras el dongle **no tiene ningún propietario** (nuevo o borrado), sin límite de tiempo;
  - **BOOT mantenido 2,5 s** con el dongle en marcha -> 60 s de emparejamiento (la pantalla lo muestra con cuenta
    atrás). No choca con la pulsación corta (30 ms..1 s, cicla A/B/C, sin cambios) ni con el modo descarga del ESP32
    (BOOT pulsado al arrancar: solo se lee en el reset).
  - **BOOT mantenido 10 s** -> borra todos los propietarios (la pantalla avisa desde los 2,5 s con «suelta para
    emparejar / sigue para borrar»; a los 10 s borra y queda en emparejamiento automático).
  - Nunca entra solo en emparejamiento por «hace rato que no se conecta un propietario» (sería un agujero).
- Firmware antiguo (sin CAP_SEC): el cliente sigue conectando en claro, con un aviso de «conexión sin cifrar:
  actualiza el firmware».
- Por cable (CDC, `-p COMx`) no hay cifrado ni autenticación: el cable es acceso físico. Desde CDC también se puede
  emparejar sin BOOT (`pair ...`, ver abajo).

## Identificadores

- `dongle_id`: 8 bytes fijos del dongle = primeros 8 bytes de SHA-256("riotkvm-dongle" || MAC base de eFuse).
  Hex en minúsculas para mostrar/guardar.
- `client_id`: 8 bytes aleatorios por instalación del cliente, en `<state_dir>/client_id` (hex). Lo comparten GUI,
  CLI y MCP (mismo directorio de estado).
- Nombre del equipo: 1..24 bytes UTF-8 (por defecto el hostname recortado), solo para mostrar.

## Anuncio (advertising)

Manufacturer data, company id `0xFFFF` (pruebas): `[0xFF, 0xFF, 'R', 'K', ver=2, flags:u8, dongle_id:8]` (13 B + 2 de
cabecera AD). **Va en el scan response**, no en el ADV (cambio respecto al primer borrador): en el ADV legacy (31 B) ya
estan los flags (3 B) y el UUID de 128 bit (18 B), y 21 + 15 = 36 no cabe. El scan response lleva el manufacturer data y
el nombre, que cabe entero hasta 14 caracteres; uno de 15..20 se anuncia recortado a 14 como «nombre abreviado» (AD
0x08), y el nombre GAP y el de INFO siguen enteros. El cliente (btleplug) junta ADV y scan response, asi que no le cambia
nada; el filtro por UUID del ADV sigue igual.
`flags`: bit0 = en emparejamiento, bit1 = en uso (un propietario autenticado conectado), bit2 = tiene propietarios.
Un firmware anterior no lleva este bloque.

## INFO

`caps` gana el bit10 `CAP_SEC = 0x400`. INFO sigue legible sin autenticar (versión, caps, nombre) y añade al final
`dongle_id:8` y `sec_flags:u8` (mismos bits que el anuncio). `proto_version` (INFO[0]) pasa a **2**. El cliente
acepta 1 (en claro, con aviso) y 2.

## Ops nuevas (en claro, antes de autenticar)

Formato de registros igual que v1: `[op][len][payload]`. Cadenas de bytes largas van en **trozos** `[parte:u8][..16 B]`
para caber con MTU 23 (ATT 20 B).

| op | nombre | dir | payload |
|---|---|---|---|
| 0x20 | HELLO | C->D | `client_id:8, nonce_c:16` (2 trozos: parte 0 = client_id+8 B de nonce, parte 1 = 8 B de nonce) |
| 0x86 | CHALLENGE | D->C | `nonce_d:16` (1 trozo) |
| 0x21 | AUTH | C->D | `mac_c:16` = HMAC-SHA256(K, "rk-auth-c" ‖ dongle_id ‖ client_id ‖ nonce_c ‖ nonce_d)[..16] |
| 0x87 | AUTHED | D->C | `mac_d:16` = HMAC-SHA256(K, "rk-auth-d" ‖ …mismo…)[..16], seguido de `flags:u8` (bit0 = ha desplazado a otro) |
| 0x22 | PAIR | C->D | `client_id:8, pub_c:32, nlen:u8, nombre:nlen` en trozos de 16 B (parte 0,1,2…) |
| 0x88 | PAIR_OK | D->C | `pub_d:32` en trozos de 16 B |
| 0x89 | NEED_AUTH | D->C | vacío: el dongle pide HELLO (también tras cualquier orden sin autenticar) |

- HELLO de un `client_id` desconocido -> ERR `NOT_OWNER` (9).
- PAIR fuera de emparejamiento -> ERR `NOT_PAIRING` (10); con 4 propietarios -> ERR `FULL` (11).
  Un `client_id` ya propietario que vuelve a emparejar **sustituye** su clave (reinstalación).
- Cualquier otra orden sin autenticar -> ERR `AUTH` (12) y se descarta (no llega al HID). Una conexión que no se
  autentica en **5 s** se corta.
- Clave de propietario: `K = HKDF-SHA256(ikm = X25519(priv, pub_otro), salt = dongle_id ‖ client_id, info =
  "riotkvm owner v1", 32 B)`. El dongle genera su par X25519 en cada emparejamiento (no se guarda la privada).
- Tras PAIR_OK: el dongle guarda `{client_id, K, nombre}`, sale del emparejamiento, lo muestra («Emparejado: <nombre>»)
  y el cliente sigue con HELLO/AUTH en la misma conexión.

## Sesión cifrada (tras AUTHED)

- `keys = HKDF-SHA256(ikm = K, salt = nonce_c ‖ nonce_d, info = "riotkvm session v1", 32 B)`:
  `k_cd = keys[0..16]` (cliente->dongle), `k_dc = keys[16..32]`.
- Cada escritura CMD y cada notificación EVT es **un** bloque AES-128-CCM: `ciphertext ‖ tag:8` (tag de 8 B).
  El contenido en claro es la concatenación de registros v1 de siempre.
- Nonce (13 B) = `dir:u8 (0 = C->D, 1 = D->C) ‖ contador:u64 LE ‖ 0x00 ×4`. Contador implícito: empieza en 0 en cada
  sentido y sube 1 por bloque (GATT sobre un enlace es fiable y en orden). AAD vacío.
- Un bloque que no descifra -> el dongle corta la conexión (y el cliente reconecta y se autentica de nuevo).
- Límites: con MTU 23 caben 12 B de registros por bloque; el cliente pide MTU grande (macOS da 185+) y reparte los
  registros en bloques que quepan en `MTU - 3`.

## Uso y desplazamiento

- El dongle admite hasta **3** conexiones BLE a la vez, pero solo **una autenticada**: un propietario que se
  autentica desplaza al propietario anterior (flag en AUTHED); una conexión sin autenticar nunca desplaza a nadie.
- El cliente, antes de conectar a un dongle con flag «en uso» que no es él, pregunta en la GUI («En uso por otro
  equipo: ¿quitárselo?»). La CLI/MCP no desplazan sin `--take` (MCP: nunca; devuelve `[ocupado]`).

## Gestión (autenticado, cifrado)

| op | nombre | dir | payload |
|---|---|---|---|
| 0x24 | OWNERS | C->D | vacío -> responde un EVT OWNER por propietario |
| 0x8A | OWNER | D->C | `slot:u8, client_id:8, nlen:u8, nombre` (trozos si hace falta) |
| 0x25 | FORGET | C->D | `slot:u8` (0xFF = a mí mismo: «Liberar este dongle»). Si queda sin propietarios, entra en emparejamiento |

## CDC (cable)

- `owners` -> una línea por propietario `slot=N id=<hex> name=<nombre>`.
- `pair <client_id hex16> <pub_c hex64> <nombre>` -> `pair=<pub_d hex64> id=<dongle_id hex16>` (sin BOOT: cable).
- `forget <slot>` / `forget all`.
- `info` añade `id=<dongle_id> owners=N pairing=0|1`.

## Cliente

- Almacén `<state_dir>/dongles.json` (permisos 0600): `{ "<dongle_id>": { "name": "...", "key": "<base64 32 B>",
  "paired_at": "<iso>", "ble": ["<id del sistema>", ...] } }`. Lo leen GUI, CLI y MCP.
- Conexión automática: solo a dongles del almacén (por `dongle_id` del anuncio), el recordado primero; un dongle con
  firmware antiguo (sin manufacturer data) se sigue aceptando como hasta ahora, con el aviso.
- GUI, cajón **Dongle**, primera pestaña **«Dongles»**: lista de lo que se ve (nombre, barras de señal, estado:
  *Tuyo*, *Conectado*, *En uso por otro equipo*, *Para emparejar*, *De otro*, *Firmware antiguo*), con
  **Conectar** / **Emparejar** / **Olvidar**, y la lista de propietarios del dongle conectado (OWNERS) con
  «Quitar» y «Liberar este dongle». Texto de ayuda: «Mantén BOOT 2,5 s para emparejar otro equipo».
- Textos en ca/es/en, cortos (test `texts_stay_short`).

## Concreciones de la implementacion (firmware 1.5.0)

- **Trozos**: registro `[op][len][parte:u8][datos: 1..16 B]`. La parte 0 empieza el mensaje (y descarta uno a medias);
  las siguientes van seguidas (1, 2...). El mensaje acaba cuando tiene su longitud (HELLO 24 B, PAIR 41 + `nlen`); una
  parte fuera de orden o un mensaje que se pasa de largo -> ERR `MALFORMED`. Cualquier tamano de trozo 1..16 vale.
- **AUTH** va sin trozo: `len = 16`, solo `mac_c` (el dongle acepta tambien `[0][16 B]`, `len = 17`). **CHALLENGE** si
  lleva la parte: `[0][nonce_d:16]`. **AUTHED** es lo ultimo en claro.
- AUTH incorrecto (o sin CHALLENGE previo) -> ERR `AUTH` + NEED_AUTH; el reto es de un solo uso: hace falta otro HELLO.
  Un propietario borrado entre HELLO y AUTH -> ERR `NOT_OWNER`.
- **NEED_AUTH** tambien al suscribirse a EVT sin autenticar. El dongle solo notifica a conexiones suscritas: el
  cliente se suscribe a EVT **antes** de HELLO/PAIR.
- **PAIR_OK** da otros 5 s para HELLO/AUTH en la misma conexion. PAIR con fallo interno de la criptografia -> ERR `BUSY`;
  nombre fuera de 1..24 bytes o con caracteres de control -> ERR `RANGE`.
- Dentro de la sesion, HELLO/AUTH/PAIR -> ERR `UNKNOWN_OP`. Las notificaciones cifradas no se parten: una que no cabe en
  `MTU - 3` se descarta sin gastar contador (EVT STATS, 19 B, necesita MTU >= 30). Una notificacion que NimBLE no acepta
  tampoco gasta contador.
- **OWNER**: `slot:u8, client_id:8, nlen:u8, nombre` siempre en trozos, de 16 B o menos para que cada registro quepa en
  una notificacion cifrada (9 B con MTU 23). Sin marca de fin: el cliente manda PING detras de OWNERS.
- Si se borra el propietario de la sesion (FORGET 0xFF, `forget` por CDC o BOOT 10 s), el dongle corta esa conexion.
- Conectar no toca el HID: el soltado de teclas al cambiar de cliente se hace al **autenticarse** el nuevo y al irse el
  autenticado. Lo que el autenticado escribio antes de irse se ejecuta; lo de uno desplazado, no.
- Hasta 3 conexiones: es el `CONFIG_BT_NIMBLE_MAX_CONNECTIONS` de la libreria precompilada de pioarduino (no hace falta
  tocar sdkconfig; `CONFIG_BT_CTRL_BLE_MAX_ACT = 6` deja sitio al anuncio).
- **CDC**: `owners` acaba con una linea `owners=N` (tambien con 0) para marcar el fin. `pair` responde `err args`,
  `err full`, `err range` (nombre) o `err crypto`. `status` anade `ble_conns=N` y `stats` los contadores `ble_auth`,
  `ble_authfail`, `ble_unauth`, `ble_badblk`, `ble_toobig`.
- **NVS**: espacio `owners`, una clave por slot (`o0`..`o3`) con `{client_id, K, nlen, nombre}`. Borrar todo vacia el
  espacio.
- **Pantalla**: BOOT 2,5 s -> «! BOOT MANTENIDO / suelta: emparejar / sigue: borrar Ns» con barra; ventana de 60 s ->
  «EMPAREJANDO» con cuenta atras; 4 s de «Emparejado: <nombre>» o «PROPIETARIOS BORRADOS». Sin propietarios, la fila
  `ble` muestra `[PAIR] nuevo`. Soltar BOOT entre 1 y 2,5 s no hace nada.
- **Criptografia**: IDF 6 trae mbedtls 4 (TF-PSA-Crypto), donde `mbedtls_ccm`, `mbedtls_hkdf`, `mbedtls_md` y
  `mbedtls_ecdh` ya no son API publica: todo va por PSA crypto (`psa_raw_key_agreement` X25519, `PSA_ALG_HKDF`,
  `PSA_ALG_HMAC`, `PSA_ALG_AEAD_WITH_SHORTENED_TAG(PSA_ALG_CCM, 8)`).

## Concreciones del cliente (implementación)

- El `manufacturer data` llega en la *scan response*: el cliente toma `adv` de `manufacturer_data[0xFFFF]` y espera
  a tenerlo antes de elegir; el nombre bueno es el de INFO (el del anuncio puede ir recortado). Si INFO dice
  *in use* y no se pidió desplazar, el cliente no hace HELLO (`[ocupado]`), aunque el anuncio llegara sin scan response.
- Lista de propietarios: tras `OWNERS` el cliente manda `PING seq=0xFFFF`; el `PONG` de esa secuencia cierra la lista.
  Los `OWNER` se reensamblan solo en trozos.
- MTU: btleplug no deja pedirlo (lo negocia el sistema). Con cifrado y MTU < 30 los `STATS` dan error claro en vez de
  pedirse; los bloques se reparten a `MTU-3-8` bytes de registros.
- Desplazar solo con petición explícita: `--take` (CLI, implica conexión directa), botón «Conectar» + confirmación
  (GUI). El servicio de fondo y el MCP **nunca** desplazan: devuelven `[ocupado]`. Tras autenticar, la petición de
  desplazar se consume (si luego otro equipo se lo lleva, no se recupera solo).
- Errores con prefijo: `[no-propietario]`, `[ocupado]`, `[no-emparejando]`, `[lleno]`, `[autenticación]`,
  `[cifrado]`; enlace en claro: aviso «conexión sin cifrar» (barra de estado de la GUI, stderr del CLI, `link` del MCP).
- `riotkvm-cli`: `riotkvm dongles`, `riotkvm pair [--name]`, `riotkvm forget <id|nombre> [--local]`,
  `riotkvm owners [--quitar N]`, flag global `--take`.

## Vectores de prueba

Comprobados en `client/riotkvm-core/src/sec.rs` (test `vectores_fijos`). Todo en hex.

| Entrada | Valor |
|---|---|
| MAC BLE | `24:6f:28:01:02:03` |
| `client_id` | `0102030405060708` |
| privada del cliente (X25519) | `11` × 32 |
| privada del dongle (X25519) | `22` × 32 |
| `nonce_c` | `c0c1c2c3c4c5c6c7c8c9cacbcccdcecf` |
| `nonce_d` | `d0d1d2d3d4d5d6d7d8d9dadbdcdddedf` |

| Salida | Valor |
|---|---|
| `dongle_id` | `29f1875be5c44e65` |
| pública del cliente | `7b4e909bbe7ffe44c465a220037d608ee35897d31ef972f07f74892cb0f73f13` |
| pública del dongle | `0faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f20` |
| X25519 compartido | `9e004098efc091d4ec2663b4e9f5cfd4d7064571690b4bea97ab146ab9f35056` |
| `K` (clave de propietario) | `b3ddd45ff2e954098a30d1a86b7f6bb7e2c42d31ec49efedb3cddc551c422faa` |
| `mac_c` (AUTH) | `63b26aa104d8addfb7bda29ebcb948c6` |
| `mac_d` (AUTHED) | `c9d51ff367426d9f52a37df0b507e36b` |
| `k_cd` | `f1bcd1891e51516000abd1ec11733e50` |
| `k_dc` | `8508a1a748d029a3e1f216d0c6b82499` |
| nonce CCM dongle→cliente, ctr 1 | `01010000000000000000000000` |
| bloque cliente→dongle ctr 0 (`KEY_DOWN 4`, `KEY_UP 4` = `010104020104`) | `ffc76e7bcf33d0cd2d3fc1300071` |
| bloque dongle→cliente ctr 0 (`STATE` = `8103350002`) | `6886df4c7601ea53a96e4d3a8e` |
| bloque dongle→cliente ctr 1 (`PONG` = `8206070010270000`) | `bf503c7ae8ed161b5ae7bf45964d2f49` |
| HELLO en trozos | `201100` ‖ `client_id` ‖ `nonce_c[0..8]` ‖ `200901` ‖ `nonce_c[8..16]` |
