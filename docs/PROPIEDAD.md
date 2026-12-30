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

Manufacturer data en el ADV (no en el scan response, que lleva el nombre), company id `0xFFFF` (pruebas):
`[0xFF, 0xFF, 'R', 'K', ver=2, flags:u8, dongle_id:8]` (13 B + 2 de cabecera AD).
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
