# RiotKVM - identidad visual (fuente única)

Origen: `src/ui_lcd.cpp` y `src/ui_assets.h` (LCD 80x160). La GUI del cliente adopta lo mismo. Si cambia algo, se cambia aquí y en `ui_lcd.cpp`.

## 1. Paleta
| Nombre | Uso | RGB565 | Hex |
|---|---|---|---|
| NEGRO | fondo (siempre) | 0000 | #000000 |
| VERDE (fósforo) | color principal, texto, marcos | 07E8 | #00FF46 |
| VERDE_OSC | tibias, decoración, scanlines (no texto) | 02C3 | #005A1E |
| ÁMBAR | modo A, avisos, `[ .. ]`, `[ zz ]` | FD80 | #FFB000 |
| CIAN | modo B, valores/datos | 06FF | #00DCFF |
| MAGENTA | 2º acento: BLE enlazado, actividad HID | F819 | #FF00C8 |
| ROJO | error (`[FAIL]`, SD ausente) | F945 | #FF2828 |
| HUESO | cráneo, texto destacado | D7FA | #D2FFD7 |
| GRIS | texto secundario, bordes inactivos | 6BCD | #6E786E |
| BLANCO | solo flash del splash | FFFF | #FFFFFF |

## 2. Color por modo
A **CARGO** (solo almacenamiento) = ámbar. B **BOARDING** (teclado+ratón) = cian. C **FULL PIRATE** (ambos; en el LCD se muestra "FULL") = verde. Magenta nunca es color de modo: es "enlazado/actividad".

## 3. Nombres y etiquetas
- Marca: `RiotKVM` (antes QKVM; en el LCD en tamaño 2: 7 letras = 84 px). Lemas opcionales: "no cure, no pay", "jolly roger OS".
- Estados, siempre 6 caracteres: `[ OK ]` verde, `[ .. ]` ámbar (esperando), `[FAIL]` rojo, `[ zz ]` ámbar (suspendido), `[idle]` verde / `[used]` magenta (HID).
- Filas de estado: `usb` (host / wait / sleep), `hid`, `sd` (tamaño, p. ej. `59.6G`, o `no card`), `ble` (`linked` magenta / `scan` ámbar).
- Cambio de modo: marco ámbar + `! CAMBIANDO RUMBO...`. Prompt: `> `, cursor bloque `_`.

## 4. Iconos y calavera (1 bit, en `docs/ui/assets/`, fondo transparente)
Generados con `python tools/export_assets.py` desde `ui_assets.h` (no editar a mano).
- Calavera (hueso D2FFD7 + tibias 005A1E + órbitas verdes): `skull_16/32/48/64/256.png` y `skull.ico` (16/32/48/256) para ventana/instalador. Origen 64x64; 64 y 256 son escalado entero (nítido), 16/32/48 son reducción suavizada.
- Iconos de modo 40x40 (y x2, x4 = 80/160): `mode_A_cargo_*.png` (ámbar), `mode_B_boarding_*.png` (cian), `mode_C_full_*.png` (verde).
- Escalar siempre con vecino más próximo (sin suavizar) salvo los tamaños pequeños ya exportados.

## 5. Tipografía
Monoespaciada, sin suavizado artístico. LCD: bitmap Font0 6x8 de LovyanGFX (tamaño 1/2/3). GUI: recomendado **JetBrains Mono** embebida (SIL OFL 1.1, libre, redistribuible con el instalador; ~270 KB por peso, con 1 peso Regular y 1 Bold basta). Alternativa sin embebido: Cascadia Mono/Consolas (Windows), DejaVu Sans Mono (Linux, licencia libre Bitstream Vera). Tamaño de cuerpo 10-12 pt.

## 6. Reglas
- Fondo siempre negro; texto verde/hueso. Contraste mínimo 4.5:1 sobre negro para texto: GRIS (~4.6:1) es el límite inferior; VERDE_OSC (~2.6:1) solo decoración, nunca texto.
- Bordes: 1 px, verde (activo) o gris (inactivo); aviso = ámbar; sin esquinas redondeadas ni degradados ni sombras.
- Espaciado: rejilla de 8 px en la GUI (1 carácter = 1 celda del LCD); margen 4-8 px; una fila de estado = una línea de texto.
- Barras de estado: prefijo de 6 caracteres (`[ OK ] usb`), etiqueta en minúsculas.
- Animación: solo los eventos puntuales: splash (~1,2 s), parpadeo de ojos, cursor, aviso de modo, destello de actividad HID. **Nada continuo**: sin scroll, sin respiración, sin lluvia Matrix permanente; la pantalla en reposo está quieta (el LCD se atenúa por inactividad).
- Scanlines: solo decorativas y estáticas, VERDE_OSC al <=20 %.

## 7. Equivalencias LCD <-> GUI
| LCD | GUI |
|---|---|
| Cabecera/icono con color de modo (ámbar/cian/verde) + nombre | Franja superior de 1 línea con el color del modo, icono de modo 40/80 px, nombre en negrita |
| Filas `[ OK ] usb / hid / sd / ble` | Barra de estado inferior o panel lateral, mismas 4 etiquetas, mismos colores |
| Actividad HID `[used]` magenta | Indicador magenta que se apaga solo (sin contenido de teclas) |
| Mini-calavera (splash/ojos) | `skull.ico` como icono de ventana/instalador y `skull_32/64` en cabecera; ojos magenta = BLE enlazado (opcional) |
| `! CAMBIANDO RUMBO...` marco ámbar | Diálogo/banner ámbar durante el cambio de modo |
| Atenuación por inactividad | Sin equivalente; no atenuar la GUI |

## 8. Interfaz v2: tres temas, un sistema
Código: `client/riotkvm-gui/src/theme.rs` (tokens), `kit.rs` (componentes), `icons.rs` (iconos). Prototipo navegable del diseño: artifact «RiotKVM: prototipo de interfaz v2».

- **Temas**: Hacker (este documento, §1–6), Claro y Oscuro. Claro y Oscuro comparten paleta: rampa neutra fría `N0 #FFFFFF · N50 #F5F6F8 · N100 #ECEEF2 · N200 #E0E3E9 · N300 #CAD0D8 · N400 #9CA3AE · N500 #646C78 · N600 #4B525D · N700 #343940 · N800 #24282E · N850 #1C1F24 · N900 #15171B · N950 #0E1013` y tonos con paso 400 (oscuro) / 600 (claro): azul `#4C9BFF/#006FFF`, verde `#3DCC6B/#147A3A`, magenta `#EE5CC6/#A8208A`, turquesa `#38C6DE/#0A7286`, violeta `#9B87FF/#6847E0`, rojo `#FF6B66/#C62F28`, y amarillo limón `#FFD43B`. El botón primario es `#006FFF` en los dos.
- **Sin naranjas ni marrones** en Claro/Oscuro. El amarillo solo como relleno con texto oscuro (chip «Esperando», «Permiso», «BIOS»), nunca como color de texto.
- **Significado fijo**: lo tienes tú = azul (ámbar en hacker) · agente = magenta · bien = verde · error = rojo · espera/aviso = amarillo · modos A/B/C = violeta/turquesa/verde (ámbar/cian/verde en hacker).
- **Jerarquía de botones**: un primario por zona (Capturar); secundario (borde); transparente (acciones de la barra, pestañas); peligro (borde rojo); relleno de estado (Soltar azul, Tomar control magenta). Tamaños 26/32/38 px. Las teclas de un atajo se dibujan como teclas físicas dentro del botón o la explicación.
- **Explicaciones al pasar el ratón** en todo lo que no se explica solo: título, para qué sirve y atajo. Salen a los 0,1 s y se van al instante.
- **Ratón siempre a la vista** (Auto · Abs · Rel): con un dongle todavía poco robusto, poder forzarlo en un clic importa más que ahorrar sitio.
- **Estado en el marco**: la pestaña pegada al vídeo y el color del marco dicen quién manda (libre, capturado, agente, agente parado, sin enlace). Nada de franjas extra.
- **Cajón lateral** para todo lo que se configura (Vídeo, Pegar, Ajustes, Dongle) y para el Terminal; se ensancha arrastrando su borde izquierdo (el asa gris lo indica); el terminal y Ajustes recuerdan su ancho. Ajustes va en dos columnas: la lista de secciones con icono a la izquierda (la elegida con barra de acento) y su contenido a la derecha. Las pestañas de Dongle (Dongles, Firmware, microSD) van subrayadas y apoyadas en su línea. En las dos, el hover solo cambia el color del texto: nunca se parece a lo elegido.
- **Pestaña Dongles** (primera del cajón Dongle, docs/PROPIEDAD.md): el nombre del dongle arriba; «Cerca» lista lo que se ve con barras de señal, nombre, estado en color (Conectado verde, Tuyo/Para emparejar acento, En uso/Firmware antiguo aviso, De otro apagado) y un botón por fila (Conectar, Emparejar, Olvidar); el conectado va como tarjeta elegida. Quitarle el dongle a otro equipo pide confirmación. Debajo, los propietarios del conectado («este equipo» marcado, «Quitar» en los demás) y «Liberar este dongle» (peligro, con confirmación). Sin cifrado, la barra de estado lleva la etiqueta de aviso «sin cifrar» con la explicación al hover.
- **Modo del dongle desde la barra**: el chip del modo (Full, Solo HID, Solo SD) abre un menú para cambiarlo; pide confirmación diciendo qué pierde el servidor, porque el dongle se reinicia (`Cmd::SetMode`, orden `mode a|b|c` del firmware).
- **Barra superior en tres zonas**: marca y modo a la izquierda; en el centro todo lo que actúa sobre el servidor, con Capturar en el centro de la ventana (ratón · sistema · **Capturar** · Teclas · Pegar · Vídeo); a la derecha los paneles (Terminal, Ajustes, Dongle). Ratón y sistema son controles segmentados compactos y secundarios (`kit::seg_compact`: 24 px, sin fondo, borde fino, lo elegido con tinte de acento, ≥30 px por opción). El sistema va solo con logos: Windows, la manzana y el pingüino con la insignia de X11 o de Wayland (Linux se separa por sesión gráfica, no por distribución).
- **Ajustes › Luz**: vista previa del dongle con su luz (color, brillo y halo); tres tarjetas (Automática, Color fijo, Apagada); muestras redondas (con cian) y «+» para cualquier otro color; brillo con sol pequeño y grande.
- **Capturar de ancho fijo** en todos sus estados (Capturar, Soltar, Sin enlace, Tomar control), sin las teclas del atajo dentro, para que el centro no se mueva; con poco ancho el ratón va solo con iconos.
- **Modo privado en la barra solo con un agente**: el botón del parche en el ojo sale cuando hay un agente conectado (o el modo privado está puesto); encendido va relleno de amarillo con «Privado». Todo lo demás de los agentes está en **Ajustes › Agentes**: MCP en Claude Code y Codex, modo privado y «Empezar en modo privado» (`private.txt`), confiar en el terminal, olvidar permisos e historial. Ajustes › Terminal queda en perfil, orden propia y tamaño de letra. Ya no hay cajón del agente.
- **Marco del vídeo ceñido a la imagen**: pestaña y marco se ajustan a la proporción del vídeo y se centran en el hueco, sin bandas grises dentro del marco. Ventanas flotantes solo para decidir (permiso de un agente, pegar un texto largo).
- **Terminal**: siempre oscuro (pizarra azulada `#10131A` en Claro/Oscuro con ANSI de la misma familia; negro y verde fósforo en Hacker), JetBrains Mono. Un aviso al pie dice a dónde va el teclado (punto relleno del color de acción = al terminal). Con el terminal abierto, ⌘+/⌘−/⌘0 cambian su letra, no el zoom de la ventana.
- **Calavera de la barra**: sus ojos dicen el estado del enlace: verdes con el dongle conectado, rojos con el agente al mando, apagados sin enlace.
- **Iconos propios**, trazo 1,8 sobre 24 px: esquinas de encuadre con el puntero (capturar), esquinas con una flecha que sale (soltar), mano (tomar control), cabo roto (sin enlace), teclado con barra espaciadora (teclas), hoja que baja al teclado (pegar), loro (agente), timón (ajustes), dongle con rayo (dongle), pantalla con «play» (vídeo), rack (servidor), círculo mitad y mitad (apariencia), bombilla (luz), globo (idioma), «i» (info), flecha en círculo (volver a buscar), ojo de buey con `>_` (terminal, shell), mira (abs), flechas (rel). Los perfiles Claude Code y Codex llevan su logo monocromo; «Otro» lleva la llama de Ollama como guiño (Simple Icons, en `riotkvm-gui/assets/logos/`), teñido con la tinta del tema: en blanco y negro. En Hacker la barra va en texto, como el LCD, salvo con poco ancho.
- **Tipografía**: Inter (Claro/Oscuro) y JetBrains Mono (Hacker, teclas y datos), embebidas (SIL OFL 1.1).

## Textos

- Cada texto hace un solo trabajo y cabe en una o dos líneas; el detalle técnico va al hover. Los nombres de botón, pestaña y chip tienen como mucho 24 caracteres y el resto 112: lo comprueba el test `texts_stay_short` de `i18n.rs` en los tres idiomas de `riotkvm-gui/assets/texts.csv`, donde están todos los textos (ver `client/README.md`, 3c-bis).
- Sin mayúsculas de alarma («AVISO», «NO», «BORRA»): el color y el contexto ya avisan.
- Una acción se llama igual en todas partes (Pegar en la barra, en el cajón y en su botón).
