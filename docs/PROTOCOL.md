# Protocolo del dongle RiotKVM

Estado: **etapa 1** (solo CDC de texto). El protocolo BLE binario versionado se define en la etapa 2.

## CDC (puerto serie USB, 115200 8N1 nominal; la velocidad es irrelevante)

- Una orden por linea, terminada en `\n` o `\r` (se ignoran lineas vacias, vale `\r\n`). Maximo **255 bytes** por linea: si se supera, se descarta toda la linea y se responde `err overflow`.
- Respuesta: una linea terminada en `\r\n`. Se pueden enviar varias ordenes sin esperar el `ok` (cola RX del dongle: 2048 bytes; se procesan en orden).
- Los enteros son decimales (en `kd`/`ku` tambien `0x..`). Basura o argumentos de mas/menos -> `err args`.
- La salida del dongle es no bloqueante: si el host no lee, las respuestas se descartan (nunca bloquea el HID).

| Orden | Efecto | Respuesta |
|---|---|---|
| `type <texto>` | Escribe texto ASCII (layout en_US). Todo lo que hay tras el primer espacio, incluidos espacios finales. Bytes >= 0x80 o sin tecla se saltan | `ok` / `err nonascii skipped=N` / `err busy` ... |
| `kd <uso>` / `ku <uso>` | Pulsa / suelta un uso HID (1..0xA4 o modificadores 0xE0..0xE7). Fuera de rango -> `err range`; mas de 6 teclas -> `err rollover` | `ok` / `err ...` |
| `kall` | Suelta teclado y botones de ambos ratones | `ok` |
| `mm dx dy [rueda]` | Ratón relativo; se **recorta** a -127..127 | `ok` / `err ...` |
| `ma x y [rueda]` | Ratón absoluto, x,y recortados a 0..32767 (un informe absoluto (0,0) sin botones se envia como x=1: Windows descarta el todo-cero) | `ok` / `err ...` |
| `mbr mask` / `mba mask` | Botones del ratón relativo / absoluto (bits 0..4; > 0x1F -> `err range`) | `ok` / `err ...` |
| `status` | `host=<0/1 enumerado> leds=0xNN hidready=<0/1> susp=<0/1> proto=<boot/report> sd=<0/1> mode=<A/B/C> ble=<0/1> mtu=N ble_itvl_ms=X` | linea |
| `info` | `fw=X.Y.Z name=<nombre> proto=1 mode= led= rst= crashes= safe= ble_started= [diag BLE] build="..." sd_mb= boot_sd_ms= boot_usb_ms= sd_init_ms= cfg_len= n_itf=` (`fw=` es la version semver del firmware, de `src/version.h`; firmwares anteriores al versionado respondian `fw=etapa2`; `proto=` es la version del protocolo BLE; `led=` el ajuste de la luz, como `led` (desde 1.2.0); `name=` el nombre del dongle, como `name` (desde 1.3.0; antes siempre `RiotKVM`); `rst` = esp_reset_reason; `safe=1` = BLE desactivado tras 2 caidas) | linea |
| `stats` / `stats reset` | Contadores (dos lineas): HID (`cmd_*`: desde el evento RX hasta que termina el envio; `snd_*`: duracion de la llamada tud_hid_n_report (envio sin espera, desde la etapa de latencia)) y SD (`sd_*`) | lineas / `ok` |
| `rep` | Diagnostico HID: por ID de informe (1 teclado, 2 raton rel, 3 raton abs) `idN n=<enviados> fail=<fallos> last=<ultimos bytes en hex, sin el ID>`. ID3: byte0 = botones (bits 0..4), luego X (u16 LE), Y (u16 LE), rueda, pan. `stats reset` lo pone a cero | linea |
| `lat` | Latencia interna del dongle en us, UNA linea: `queue n= avg= max= h=b0,..,b7 deliver n= avg= max= h=...`. `queue` = recepcion (evento RX CDC o escritura BLE) -> inicio de ejecucion; `deliver` = recepcion -> fin de la transferencia IN del informe HID (el host ya lo leyo; incluye hasta 1 ms de sondeo USB). Buckets (us): <250,<500,<1000,<2000,<4000,<8000,<16000,>=16000. `stats reset` tambien la pone a cero. Solo cuentan `kd/ku/mm/ma/mbr/mba` por CDC y escrituras BLE (no `type`) | linea |
| `ble params` | Diagnostico de la conexion BLE: `hist(ms:itvl/st)=` cambios de intervalo desde el CONNECT (ms:intervalo/estado HCI, 59 = parametros inaceptables rechazados por el central), `itvl_ms lat want_ms upd_rc upd_tries upd_events slow_adv` | linea |
| `ble want MIN [MAX]` | Intervalo de conexion pedido (unidades de 1,25 ms; 6 = 7,5 ms) | `ok` / `err range` |
| `ble slowadv 0\|1` | Anuncio lento (400-500 ms) mientras hay cliente (por defecto 1) | `ok` |
| `mode [a\|b\|c]` | Sin argumento: `mode=X`. Con argumento: `ok` y el dongle guarda el modo en NVS, suelta todo y se reinicia (otro PID, otro COM) | `ok` |
| `led` / `led auto` / `led off` / `led RRGGBB [brillo]` | Luz (LED RGB APA102). Sin argumento: `led=auto\|off\|RRGGBB@NN`. `auto` = color segun el estado (modo, BLE, fallo de SD: el de siempre); `RRGGBB` (hex, admite `#`) = color fijo con brillo 0..100 % (sin brillo se conserva el anterior; defecto 35, el brillo de `auto`); `off` = apagado. Se aplica al momento y es **persistente** (NVS, tras 1 s sin cambios; sobrevive a reinicios; de fabrica `auto`). Desde firmware 1.2.0 (antes: `err unknown`) | `ok` / `err args` / `err range` |
| `name` / `name NUEVO` | Nombre del dongle (por si tienes varios). Sin argumento: `name=<nombre>`. `NUEVO`: 1..20 caracteres de `A-Z a-z 0-9 . _ -` (sin espacios: va en `info` como `name=`). Es el nombre BLE (GAP y scan response; el UUID no cambia) y el de la cabecera de la pantalla (recortado con `~` si no cabe junto al modo). **Persistente** (NVS); de fabrica `RiotKVM`. El BLE re-anuncia con el nombre nuevo **al momento, sin reiniciar** (un cliente conectado sigue conectado). Los descriptores USB (`RiotKVM`) NO cambian. Desde firmware 1.3.0 (antes: `err unknown`) | `ok` / `err range` |
| `reboot` | Suelta todo y reinicia | `ok` |
| `heap`, `log`, `coredump` | Depuracion: memoria libre, trazas ESP_LOG en RTC, resumen del ultimo panic (pc + backtrace, decodificar con addr2line) | lineas |
| `ble kick` / `ble start` | Depuracion: desconecta al cliente BLE / arranca BLE si estaba en safe | `ok` |
| `bootloader` | Suelta todo, responde `ok` y reinicia en modo descarga ROM (VID_303A PID_0009) | `ok` |

Errores: `err args`, `err range`, `err overflow`, `err unknown`, `err busy` (endpoint ocupado o host suspendido que no despierta; el informe se perdio; desde 1.4.0 solo tras esperar 500 ms a que haya hueco en la cola), `err nohost` (el host no ha enumerado el dongle), `err bootproto` (el host esta en boot protocol/BIOS: no se envian informes de raton), `err rollover`, `err nonascii skipped=N`.

Soltado automatico: el dongle suelta teclas y botones (y reenvia el estado vacio) al **enumerar, desenumerar, suspender, reanudar** el bus y cuando el cliente **baja DTR** (cierra el puerto). Desde 1.4.0, al irse el cliente (DTR o BLE), con `kall` y con RELEASE_ALL se suelta **detras** de lo ya recibido: antes se borraba la cola y se perdian las ultimas teclas. Si un informe de teclado/boton falla, se reintenta hasta que el bus lo admita.

Remote wakeup: el descriptor declara remote wakeup; si el host esta suspendido, una orden HID lo despierta antes de enviar.

## Orden de arranque (importante para latencia)
Serial -> init SD -> MSC -> HID -> `USB.begin()` -> pantalla/LED.

---

# BLE v1 (etapa 2) - CONTRATO

Version de protocolo: **1**. Los valores de esta seccion son estables; cualquier cambio se avisa en `docs/handoff/firmware-dev.md` y sube el byte de version de INFO.

## Conexion
- Rol: el dongle es periferico GATT. Anuncia **de forma permanente (tambien con un cliente conectado, para que otro pueda desplazarlo)**: en los datos de anuncio el UUID de servicio (128 bit) y en el scan response el nombre del dongle (de fabrica `RiotKVM`, configurable desde 1.3.0 con SET_NAME / `name`; antes `QKVM` y `QuimKVM`; el UUID no cambia, el cliente busca por UUID) (tambien es el nombre GAP). Conectable, sin filtro.
- **Just Works, sin passkey y sin emparejamiento ni cifrado obligatorios** (decision del dueño: inseguro a proposito). Cualquier cliente puede escribir/leer sin bonding.
- **Un solo cliente**: si se conecta otro, el dongle desconecta al anterior (suelta teclas y botones) y acepta al nuevo. Al desconectar, el dongle hace `releaseAll` y vuelve a anunciar.
- MTU: el dongle acepta hasta **247** (el cliente inicia el intercambio MTU). Maximo por escritura = MTU-3 (244 con MTU 247; 20 si no se negocia).
- Parametros de conexion: el dongle solicita intervalo 7,5-15 ms, latencia 0, timeout de supervision 4 s. El central puede ignorarlos (Windows suele conceder ~7,5-15 ms; macOS minimo 11,25 ms).
- El cliente debe **suscribirse a EVT** (CCCD) para recibir estado; el dongle envia STATE al suscribirse.

## UUIDs
| Elemento | UUID | Propiedades |
|---|---|---|
| Servicio | `7d0d1000-9b6e-4b7a-8d3f-2a5c6e1f0001` | |
| CMD | `7d0d1000-9b6e-4b7a-8d3f-2a5c6e1f0002` | **Write Without Response** (cliente -> dongle) |
| EVT | `7d0d1000-9b6e-4b7a-8d3f-2a5c6e1f0003` | **Notify** (dongle -> cliente) |
| INFO | `7d0d1000-9b6e-4b7a-8d3f-2a5c6e1f0004` | **Read** |

## Formato de trama (CMD y EVT)
Una escritura (o notificacion) es una **secuencia de registros** concatenados, sin cabecera global:

```
[op:u8][len:u8][payload:len bytes]   [op][len][payload] ...
```
- Enteros multibyte en **little endian**. `len` es la longitud del payload (0..255).
- Se pueden agrupar tantos registros como quepan en MTU-3. Se ejecutan **en orden**.
- Registro con `len` que excede el fin de la escritura: se descarta ese registro y el resto de la escritura (y se notifica ERR `MALFORMED`).
- `op` desconocido: se **salta** usando `len` (compatibilidad hacia delante) y se notifica ERR `UNKNOWN_OP` (limitado a ~20/s).
- Sin respuesta por registro: el exito no se confirma. Los fallos se notifican con ERR.

## CMD: cliente -> dongle
| op | Nombre | len | Payload | Efecto |
|---|---|---|---|---|
| 0x01 | KEY_DOWN | 1 | `usage:u8` | Pulsa un uso HID de teclado (1..0xA4 o modificadores 0xE0..0xE7) |
| 0x02 | KEY_UP | 1 | `usage:u8` | Suelta ese uso |
| 0x03 | RELEASE_ALL | 0 | - | Suelta teclas y botones de ambos ratones, detras de lo ya enviado (antes de 1.4.0 borraba lo pendiente) |
| 0x04 | MOUSE_REL | 2 o 4 | `dx:i8, dy:i8 [, wheel:i8, pan:i8]` | Movimiento relativo (-127..127; -128 se trata como -127) |
| 0x05 | MOUSE_ABS | 4 o 6 | `x:u16, y:u16 [, wheel:i8, pan:i8]` | Posicion absoluta 0..32767 (valores mayores se recortan) |
| 0x06 | BUTTONS_REL | 1 | `mask:u8` | Estado de botones del raton relativo (bit0 izq, bit1 der, bit2 medio, bit3 atras, bit4 adelante; mask > 0x1F -> ERR RANGE) |
| 0x07 | BUTTONS_ABS | 1 | `mask:u8` | Igual, para el raton absoluto |
| 0x08 | WHEEL | 2 | `wheel:i8, pan:i8` | Rueda/pan por el raton relativo (sin mover) |
| 0x10 | PING | 2 | `seq:u16` | Responde EVT PONG con el mismo `seq` |
| 0x11 | GET_STATE | 0 | - | Responde EVT STATE |
| 0x12 | SET_MODE | 1 | `mode:u8` (0=A, 1=B, 2=C) | Cambia el modo USB (ver abajo): guarda en NVS, suelta todo y **reinicia el dongle** (USB se re-enumera con otro PID y la conexion BLE se corta; el cliente debe reconectar) |
| 0x13 | SET_LED | 5 | `mode:u8, r:u8, g:u8, b:u8, bright:u8` | Luz: `mode` 0 = auto (color segun estado), 1 = color fijo `r,g,b` al `bright` % (0..100), 2 = apagado (en auto/apagado `r,g,b,bright` se guardan igual: son el color fijo para la proxima vez). `mode > 2` o `bright > 100` -> ERR RANGE. **Persistente**: se guarda en NVS (sobrevive a reinicios; si nunca se ha tocado, auto). Sin respuesta (como SET_MODE); el estado se lee en INFO [8..12]. Firmware 1.2.0+ (INFO caps bit6); uno anterior responde ERR UNKNOWN_OP y el cliente lo muestra como "el firmware no admite control de la luz: actualizalo" |
| 0x14 | SET_NAME | 1..21 | `n:u8, nombre:n bytes` | Nombre del dongle: 1..20 de `A-Z a-z 0-9 . _ -` (`n = 0` = volver a `RiotKVM`). Fuera de eso -> ERR RANGE; `n != len-1` -> ERR MALFORMED. **Persistente** (NVS). Se aplica al momento: nombre GAP nuevo y re-anuncio con el scan response nuevo **sin reiniciar** ni cortar al cliente. Sin respuesta (como SET_LED); el nombre se lee en INFO [13..]. Firmware 1.3.0+ (INFO caps bit7); uno anterior responde ERR UNKNOWN_OP ("el firmware no admite renombrar el dongle: actualizalo") |
| 0x15 | SYNC | 2 | `seq:u16` | (1.4.0+, caps bit8) Barrera: responde EVT SYNCED cuando el host USB ha recogido **todos** los informes anteriores, o con error si no lo hace en 1,5 s |
| 0x16 | GET_STATS | 0 o 1 | `[reset:u8 = 1]` | (caps bit9) Contadores: responde 3 EVT STATS (páginas 0, 1 y 2). Con `1` los pone a cero antes (los mismos que `stats reset` por CDC). Otro valor -> ERR MALFORMED. Un firmware anterior responde ERR UNKNOWN_OP y el cliente lo explica |

El estado de teclas/botones es **persistente en el dongle** (KEY_DOWN deja la tecla pulsada hasta KEY_UP/RELEASE_ALL/desconexion). Maximo 6 teclas no modificadoras a la vez.

Modos: **A** = solo SD (MSC), **B** = solo teclado+ratones HID, **C** = ambos. En modo A los comandos HID fallan con ERR `NO_HID`; en B, no hay SD. Cada modo tiene un PID USB distinto (A=0x0010, B=0x0011, C=0x0001). SET_MODE se guarda en NVS. Tambien se cambia con el boton BOOT (pulsacion corta).

## EVT: dongle -> cliente (notificaciones)
| op | Nombre | len | Payload |
|---|---|---|---|
| 0x81 | STATE | 3 | `flags:u8, leds:u8, mode:u8` |
| 0x82 | PONG | 6 | `seq:u16, t_us:u32` (microsegundos del dongle desde el arranque, tomados al procesar el ping) |
| 0x83 | ERR | 2 | `op:u8, code:u8` |
| 0x84 | SYNCED | 3 | `seq:u16, code:u8` (0 = todo recogido; 1 `BUSY` = el host no lo recoge; 5 `NO_HOST`) |
| 0x85 | STATS | 17 | `page:u8, 4 × u32` (LE). Página 0: `kbd_n, kbd_fail, rel_n, rel_fail`; 1: `abs_n, abs_fail, busy_drop, boot_drop`; 2: `ble_rec, ble_drop, ble_bad, ble_conn`. `*_n` = informes que el endpoint USB ha aceptado, `*_fail` = rechazados, `busy_drop` = perdidos con BUSY, `boot_drop` = de ratón descartados en boot protocol, `ble_rec`/`ble_drop`/`ble_bad` = registros BLE recibidos, descartados y malformados o desconocidos, `ble_conn` = conexiones. Cada página cabe en una notificación con MTU 23 |

`flags` de STATE: bit0 = host USB enumerado, bit1 = host USB suspendido, bit2 = SD presente (lista), bit3 = host en boot protocol (BIOS), bit4 = HID disponible en el modo actual, bit5 = SD disponible en el modo actual. `leds`: bits del informe LED del teclado (bit0 NumLock, bit1 CapsLock, bit2 ScrollLock). `mode`: 0=A, 1=B, 2=C.
STATE se envia al suscribirse, ante GET_STATE y **cada vez que cambia** algo de lo anterior (agrupado, como mucho cada ~20 ms).
Codigos ERR: 1 `BUSY` (informe perdido: endpoint ocupado/host suspendido que no despierta), 2 `RANGE`, 3 `UNKNOWN_OP`, 4 `MALFORMED`, 5 `NO_HOST` (USB no enumerado), 6 `NO_HID` (modo sin HID), 7 `BOOT_PROTO` (raton en boot protocol), 8 `ROLLOVER` (mas de 6 teclas).

## INFO (lectura, 8 bytes; 13 desde firmware 1.2.0; 14+n desde 1.3.0)
```
[0] proto_version = 1
[1] fw_major   [2] fw_minor
[3] mode       (0=A,1=B,2=C)
[4..5] caps u16: bit0 teclado, bit1 raton rel, bit2 raton abs, bit3 MSC/SD, bit4 SET_MODE, bit5 PING, bit6 SET_LED, bit7 SET_NAME, bit8 SYNC (1.4.0+), bit9 GET_STATS
[6] fw_patch
[7] reservado (0)
[8] led_mode (0 auto, 1 fijo, 2 apagado)   [9] r  [10] g  [11] b  [12] bright (0..100)    <- solo 1.2.0+
[13] n = longitud del nombre (1..20)   [14..14+n) nombre ASCII                              <- solo 1.3.0+
```
Se puede leer en cualquier momento (no hace falta suscribirse).

Version del firmware = `fw_major.fw_minor.fw_patch` (semver, fuente unica `src/version.h`). `fw_patch` ocupa el byte [6], antes "reservado (0)": es compatible con proto=1 porque los clientes anteriores solo leen [0..5], y un firmware anterior lo deja a 0 (se lee como `X.Y.0`: los anteriores al versionado anunciaban 1.0, es decir `1.0.0`; por eso la primera version semver es 1.1.0). No sube `proto_version`. Los clientes deben seguir ignorando el byte [7] y aceptar INFO de mas de 8 bytes.

Luz (firmware 1.2.0): INFO crece a 13 bytes con el ajuste en [8..12] y caps bit6; tampoco sube `proto_version` (SET_LED es una orden nueva y opcional: un cliente viejo nunca la envia, y un firmware viejo la salta con UNKNOWN_OP). Decisiones: en color fijo el fallo de SD **no** pinta el LED de rojo (es eleccion del usuario; el fallo sigue en la pantalla y en STATE/`status`); un cambio de ajuste se pinta al momento aunque haya actividad HID (el resto de la UI espera al silencio); NVS se escribe tras 1 s sin cambios para que arrastrar el brillo no gaste flash.

Nombre (firmware 1.3.0): INFO crece a 14+n bytes (34 como mucho: con MTU 23 el central hace una lectura larga, transparente) y caps bit7; no sube `proto_version`. Nombre limitado a 20 caracteres sin espacios: el scan response legacy (31 B) lleva solo el nombre (2 + 20 B) y el `info` CDC lo muestra como `name=` sin comillas. macOS/Windows pueden cachear el nombre GAP de un dispositivo ya visto: el cliente toma el nombre de INFO al conectar, que siempre es el vigente.

Firmware 1.4.0 (no sube `proto_version`):
- **SYNC / SYNCED**: PONG solo dice que el dongle ha leido la orden; SYNCED, que el PC ha recogido las teclas.
- **Sin perdidas**: si la cola de informes (32) se llena, el dongle espera a que el host la vacie en vez de responder BUSY; si se llena la de escrituras BLE, retrasa la respuesta ATT y el cliente se frena solo. Con 1.3.0 o anterior el cliente debe limitarse a ~14 informes de teclado por escritura y dejar ~1,2 ms por informe.
- **Orden de llegada** entre teclado y los dos ratones (antes el teclado y el raton relativo adelantaban al absoluto: mover y hacer clic podia pulsar en el sitio viejo).
- El raton absoluto se declara como Mouse. En 1.4.0 se declaro como Pointer para Linux, pero macOS lo ignora; desde 1.4.1 vuelve a Mouse y en Linux los clics salen por el raton relativo (lo hace el cliente).
- Intervalo de conexion: el dongle pide 7,5 ms. Desde 1.4.1, si tras unos 4 s el equipo no lo ha concedido, pide 15 ms (macOS solo acepta 15 ms o mas; sin esto el enlace se quedaba en 30 ms).

## Orden de peticiones recomendado para el cliente
1. Escanear por UUID de servicio (NO por nombre: es configurable); conectar; negociar MTU (247).
2. Descubrir servicio; leer INFO (comprobar `proto_version == 1`); suscribirse a EVT.
3. Enviar CMD con Write Without Response; agrupar movimientos de raton en una escritura por intervalo de conexion.
4. Reconexion automatica: si se pierde el enlace, volver a escanear/conectar (el dongle ya anuncia).

## Orden CDC y BLE
`bootloader`, `stats`, `info`... son solo CDC. BLE no expone ninguna orden peligrosa. CDC sigue siendo el canal de depuracion (protocolo de texto de arriba), tambien funciona en paralelo.

## Notas de implementacion BLE (medido en este dongle, Windows 11 + bleak)
- La libreria precompilada trae NimBLE con anuncio extendido: se usa la instancia 0 con PDU legacy (ADV_IND + SCAN_RSP). UUID de servicio en el PDU principal, nombre en el scan response.
- El PID depende del modo (C=0x0001, B=0x0011, A=0x0010) y **Windows asigna un COM distinto por PID**: el cliente debe localizar el CDC por VID/PID, no por numero de COM.
- Un cliente BLE puede pedir MTU 247; con Windows se obtuvo MTU 247 e intervalo de conexion 15,00 ms.
