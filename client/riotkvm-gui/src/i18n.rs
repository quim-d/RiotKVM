//! Idioma de la GUI: català, castellano o English, en caliente.
//!
//! `t("clave")` devuelve el texto en el idioma actual; `tf!("clave", a, b)` sustituye `{0}`, `{1}`... de la
//! plantilla traducida (cada idioma puede ordenarlos a su manera). El idioma vive en un atómico global y se guarda en
//! `lang.txt` (directorio de estado de `riotkvm_core::config`). Sin fichero: el del sistema si es ca/es/en; si no, es.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::OnceLock;

const FILE: &str = "lang.txt";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Ca = 0,
    Es = 1,
    En = 2,
}

impl Lang {
    pub const ALL: [Lang; 3] = [Lang::Ca, Lang::Es, Lang::En];

    pub fn code(self) -> &'static str {
        match self {
            Lang::Ca => "ca",
            Lang::Es => "es",
            Lang::En => "en",
        }
    }

    /// Nombre del idioma en ese mismo idioma (botones del selector).
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::Ca => "Català",
            Lang::Es => "Castellano",
            Lang::En => "English",
        }
    }

    /// `ca`, `es-ES`, `en_US.UTF-8`, `ca-ES@valencia`... -> idioma, si es uno de los tres.
    pub fn from_tag(tag: &str) -> Option<Lang> {
        let base = tag.trim().split(['-', '_', '.', '@']).next().unwrap_or("").to_ascii_lowercase();
        match base.as_str() {
            "ca" => Some(Lang::Ca),
            "es" => Some(Lang::Es),
            "en" => Some(Lang::En),
            _ => None,
        }
    }
}

static CUR: AtomicU8 = AtomicU8::new(Lang::Es as u8);

/// Al arrancar: lo guardado > el idioma del sistema (si es ca/es/en) > castellano.
pub fn init() {
    let l = riotkvm_core::config::load(FILE).and_then(|t| Lang::from_tag(&t)).or_else(system).unwrap_or(Lang::Es);
    CUR.store(l as u8, Relaxed);
}

/// Primer idioma preferido del sistema que sea uno de los tres (macOS: AppleLanguages; Unix: LC_ALL/LANG...).
fn system() -> Option<Lang> {
    sys_locale::get_locales().find_map(|l| Lang::from_tag(&l))
}

pub fn lang() -> Lang {
    match CUR.load(Relaxed) {
        0 => Lang::Ca,
        2 => Lang::En,
        _ => Lang::Es,
    }
}

/// Cambia el idioma (en caliente) y lo guarda.
pub fn set(l: Lang) {
    CUR.store(l as u8, Relaxed);
    riotkvm_core::config::save(FILE, l.code());
}

fn table() -> &'static HashMap<&'static str, [&'static str; 3]> {
    static T: OnceLock<HashMap<&'static str, [&'static str; 3]>> = OnceLock::new();
    T.get_or_init(|| TEXTS.iter().map(|(k, v)| (*k, *v)).collect())
}

/// Texto de `key` en el idioma actual (la propia clave si no existe: el test lo impide).
pub fn t(key: &'static str) -> &'static str {
    t_or(key)
}

/// Como `t`, pero para textos que pueden no tener traducción (nombres de teclas): si no hay entrada, el propio texto.
pub fn t_or(key: &'static str) -> &'static str {
    table().get(key).map(|v| v[lang() as usize]).unwrap_or(key)
}

/// Sustituye `{0}`, `{1}`... en `tpl`. Lo que no sea `{número}` se copia tal cual.
pub fn fill(tpl: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(tpl.len() + 16);
    let mut rest = tpl;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('}').map(|j| (j, after[..j].parse::<usize>())) {
            Some((j, Ok(n))) if n < args.len() => {
                out.push_str(&args[n].to_string());
                rest = &after[j + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `tf!("clave", a, b)`: plantilla traducida con `{0}`, `{1}`... sustituidos.
#[macro_export]
macro_rules! tf {
    ($key:literal $(, $arg:expr)* $(,)?) => {
        $crate::i18n::fill($crate::i18n::t($key), &[$(&$arg as &dyn std::fmt::Display),*])
    };
}

/// (clave, [català, castellano, English]).
static TEXTS: &[(&str, [&str; 3])] = &[
    // ---- ventana principal y barra superior
    ("app.title", ["RiotKVM - KVM de butxaca", "RiotKVM - KVM de bolsillo", "RiotKVM - pocket KVM"]),
    ("top.settings", ["Configuració", "Ajustes", "Settings"]),
    ("top.tools", ["Dongle", "Dongle", "Dongle"]),
    ("top.tools_tip", ["Nom, firmware i microSD del dongle.", "Nombre, firmware y microSD del dongle.", "The dongle's name, firmware and microSD."]),
    // menú Vídeo
    ("vid.menu", ["Vídeo", "Vídeo", "Video"]),
    ("vid.source", ["font", "fuente", "source"]),
    ("vid.auto", ["Automàtica (capturadora si n'hi ha)", "Automática (capturadora si hay)", "Automatic (capture card if any)"]),
    ("vid.card", [" (capturadora)", " (capturadora)", " (capture card)"]),
    ("vid.none", ["Cap (sense vídeo)", "Ninguna (sin vídeo)", "None (no video)"]),
    ("vid.refresh", ["Actualitza la llista", "Actualizar lista", "Refresh list"]),
    ("vid.refresh_tip", ["Torna a cercar capturadores.", "Buscar capturadoras de nuevo.", "Look for capture cards again."]),
    ("vid.res", ["resolució / fps", "resolución / fps", "resolution / fps"]),
    ("vid.low_lat", [" (baixa latència)", " (baja latencia)", " (low latency)"]),
    ("vid.m1080", ["1080p30 · nitidesa", "1080p30 · nitidez", "1080p30 · sharp"]),
    ("vid.m720_60", ["720p60 · fluïdesa", "720p60 · fluidez", "720p60 · smooth"]),
    ("vid.m720_30", ["720p30 · lleuger", "720p30 · ligero", "720p30 · light"]),
    ("vid.mode_missing", ["el mode {0} no existeix en aquesta font: s'usa {1}", "el modo {0} no existe en esta fuente: se usa {1}", "mode {0} isn't available on this source: using {1}"]),
    ("vid.none_err", ["Sense vídeo: {0}\nSi diu «recursos», un altre programa usa la capturadora. Es reintenta cada 2 s.", "Sin vídeo: {0}\nSi dice «recursos», otro programa usa la capturadora. Reintento cada 2 s.", "No video: {0}\nIf it says «recursos», another program uses the capture card. Retrying every 2 s."]),
    ("vid.waiting", ["Esperant el vídeo...", "Esperando vídeo...", "Waiting for video..."]),
    // menú Enviar teclas
    ("keys.system", ["Sistema", "Sistema", "System"]),
    ("keys.fn", ["Funcions / BIOS", "Funciones / BIOS", "Function keys / BIOS"]),
    ("keys.stop", ["Atura", "Parar", "Stop"]),
    ("keys.start_repeat", ["Repeteix", "Repetir", "Repeat"]),
    // nombres de teclas que cambian según el idioma (el resto se muestran tal cual)
    ("Ctrl+Alt+Supr / Del", ["Ctrl+Alt+Supr / Del", "Ctrl+Alt+Supr / Del", "Ctrl+Alt+Del"]),
    ("Impr Pant", ["Impr Pant", "Impr Pant", "Print Screen"]),
    ("Alt+SysRq (luego la tecla de orden)", ["Alt+SysRq (després la tecla d'ordre)", "Alt+SysRq (luego la tecla de orden)", "Alt+SysRq (then the command key)"]),
    ("Ctrl+Alt+Retroceso", ["Ctrl+Alt+Retrocés", "Ctrl+Alt+Retroceso", "Ctrl+Alt+Backspace"]),
    ("Supr", ["Supr", "Supr", "Del"]),
    ("RePág", ["RePàg", "RePág", "PgUp"]),
    ("AvPág", ["AvPàg", "AvPág", "PgDn"]),
    // menú Pegar
    ("paste.menu", ["Enganxa", "Pegar", "Paste"]),
    ("paste.clip", ["Enganxa el porta-retalls ({0})", "Pegar el portapapeles ({0})", "Paste clipboard ({0})"]),
    ("paste.confirm", ["confirma sempre (si no, només > {0} caràcters)", "confirmar siempre (si no, solo > {0} caracteres)", "always confirm (otherwise only > {0} characters)"]),
    // avisos de la barra de estado
    ("n.busy", ["ja hi ha una feina en curs (Esc la cancel·la)", "ya hay un trabajo en curso (Esc lo cancela)", "a job is already running (Esc cancels it)"]),
    ("n.empty", ["no hi ha cap text per teclejar", "no hay texto que teclear", "nothing to type"]),
    ("n.bad_chars", ["Es saltaran {0} caràcters que el layout {1} no té: {2}", "Se saltarán {0} caracteres que el layout {1} no tiene: {2}", "{0} characters missing from layout {1} will be skipped: {2}"]),
    ("n.typing", ["teclejant {0} caràcters (Esc cancel·la)...", "tecleando {0} caracteres (Esc cancela)...", "typing {0} characters (Esc cancels)..."]),
    ("n.bad_combo", ["combinació no vàlida: {0}", "combinación no válida: {0}", "invalid key combo: {0}"]),
    ("n.sending", ["enviant: {0}", "enviando: {0}", "sending: {0}"]),
    ("n.repeating", ["repetint {0} cada {1} ms durant {2} s (Esc atura)", "repitiendo {0} cada {1} ms durante {2} s (Esc para)", "repeating {0} every {1} ms for {2} s (Esc stops)"]),
    ("n.layout", ["distribució del teclat del servidor: {0}", "distribución del teclado del servidor: {0}", "server keyboard layout: {0}"]),
    ("n.target", ["equip controlat: {0} (clics {1})", "equipo controlado: {0} (clics {1})", "controlled machine: {0} (clicks {1})"]),
    ("n.via_rel", ["pel ratolí relatiu", "por el ratón relativo", "via the relative mouse"]),
    ("n.via_abs", ["per l'informe absolut", "por el informe absoluto", "via the absolute report"]),
    ("job.paste", ["enganxar", "pegar", "paste"]),
    ("job.repeat", ["repetir {0}", "repetir {0}", "repeat {0}"]),
    // barras inferiores
    ("bar.kbd_full", ["teclat complet", "teclado total", "full keyboard"]),
    ("bar.kbd_limited", ["teclat limitat", "teclado limitado", "limited keyboard"]),
    ("bar.bios", ["BIOS (sense ratolí)", "BIOS (ratón no disponible)", "BIOS (no mouse)"]),
    ("bar.stats", [
        "vídeo {0}x{1} · edat {2}→{3} ms · dec {4} ms · descartats {5}\nenviat: tecles {6} · clics {7} · mov {8} · err {9} · hook {10} (n'ha vist {11})",
        "vídeo {0}x{1} · edad {2}→{3} ms · dec {4} ms · descartados {5}\nenviado: teclas {6} · clics {7} · mov {8} · err {9} · hook {10} (vio {11})",
        "video {0}x{1} · age {2}→{3} ms · dec {4} ms · dropped {5}\nsent: keys {6} · clicks {7} · moves {8} · err {9} · hook {10} (saw {11})",
    ]),
    ("bar.ev_write", ["esdeveniment→write", "evento→write", "event→write"]),
    ("bar.cancel_esc", ["Cancel·la (Esc)", "Cancelar (Esc)", "Cancel (Esc)"]),
    // ventanas Escribir texto y Confirmar pegado
    ("pw.title", ["Enganxa", "Pegar", "Paste"]),
    ("pw.layout", ["Es tecleja amb el layout {0} ({1}).", "Se teclea con el layout {0} ({1}).", "Typed with layout {0} ({1})."]),
    ("pw.us_physical", ["us (tecles físiques)", "us (teclas físicas)", "us (physical keys)"]),
    ("pw.server", ["servidor", "servidor", "server"]),
    ("pw.chars", ["{0} caràcters", "{0} caracteres", "{0} characters"]),
    ("pw.type", ["Tecleja-ho al servidor", "Teclear en el servidor", "Type on the server"]),
    ("pw.clear", ["Esborra", "Limpiar", "Clear"]),
    ("cp.title", ["Confirma l'enganxada", "Confirmar pegado", "Confirm paste"]),
    ("cp.summary", ["{0} caràcters, {1} línies, layout {2}. Uns {3} s.", "{0} caracteres, {1} líneas, layout {2}. Unos {3} s.", "{0} characters, {1} lines, layout {2}. About {3} s."]),
    ("cp.bad", ["Es saltaran {0} caràcters que aquest layout no té: {1}", "Se saltarán {0} caracteres que este layout no tiene: {1}", "{0} characters missing from this layout will be skipped: {1}"]),
    ("cp.type", ["Tecleja", "Teclear", "Type"]),
    ("w.cancel", ["Cancel·la", "Cancelar", "Cancel"]),
    // ---- Ajustes
    ("s.tab_target", ["Servidor", "Servidor", "Server"]),
    ("s.tab_keyboard", ["Teclat", "Teclado", "Keyboard"]),
    ("s.tab_light", ["Llum", "Luz", "Light"]),
    ("s.tab_lang", ["Idioma", "Idioma", "Language"]),
    ("s.tab_info", ["Info", "Info", "About"]),
    ("os.tip_t", ["Servidor: {0}", "Servidor: {0}", "Server: {0}"]),
    ("os.win_d", ["Windows 10 i 11, també Windows Server.", "Windows 10 y 11, también Windows Server.", "Windows 10 and 11, Windows Server too."]),
    ("os.mac_d", ["Macs amb Intel o Apple Silicon.", "Macs con Intel o Apple Silicon.", "Macs with Intel or Apple Silicon."]),
    ("os.x11_d", ["Sessió Xorg: Debian, Arch, XFCE, i3, Mint…", "Sesión Xorg: Debian, Arch, XFCE, i3, Mint…", "Xorg session: Debian, Arch, XFCE, i3, Mint…"]),
    ("os.wl_d", ["Sessió Wayland: Fedora, Ubuntu, GNOME, KDE…", "Sesión Wayland: Fedora, Ubuntu, GNOME, KDE…", "Wayland session: Fedora, Ubuntu, GNOME, KDE…"]),
    ("s.os_title", ["Sistema del servidor", "Sistema del servidor", "Server OS"]),
    ("s.advanced", ["Avançat", "Avanzado", "Advanced"]),
    ("s.clicks_via", ["Clics per:", "Clics por:", "Clicks via:"]),
    ("s.abs", ["absolut", "absoluto", "absolute"]),
    ("s.rel", ["relatiu", "relativo", "relative"]),
    ("s.rel_macos", ["Amb relatiu, el clic no funciona a macOS: usa absolut.", "Con relativo, el clic no funciona en macOS: usa absoluto.", "Relative clicks don't work on macOS: use absolute."]),
    ("s.rel_na", ["Amb relatiu, aquest ajust no s'aplica.", "Con relativo, este ajuste no se aplica.", "With relative, this setting doesn't apply."]),
    ("s.env_note", ["Fixat per RIOTKVM_ABS_BUTTONS.", "Fijado por RIOTKVM_ABS_BUTTONS.", "Set by RIOTKVM_ABS_BUTTONS."]),
    ("s.manual", ["manual", "manual", "manual"]),
    ("s.auto", ["Automàtica", "Automática", "Auto"]),
    ("s.color", ["Color fix", "Color fijo", "Fixed colour"]),
    ("s.off", ["Apagada", "Apagada", "Off"]),
    ("s.auto_d", ["Canvia segons el mode i la connexió.", "Cambia según el modo y la conexión.", "Changes with the mode and connection."]),
    ("s.color_d", ["Sempre del color que triïs.", "Siempre del color que elijas.", "Always the colour you pick."]),
    ("s.off_d", ["Sense llum, per a sales a les fosques.", "Sin luz, para salas a oscuras.", "No light, for dark rooms."]),
    ("s.color_t", ["Color", "Color", "Colour"]),
    ("s.color_more", ["Un altre color", "Otro color", "Another colour"]),
    ("s.color_custom", ["propi", "propio", "custom"]),
    ("s.prev_auto", ["Automàtica: canvia sola", "Automática: cambia sola", "Auto: changes by itself"]),
    ("s.prev_color", ["Així es veu ara la llum del dongle", "Así se ve ahora la luz del dongle", "This is how the dongle light looks now"]),
    ("s.prev_off", ["La llum del dongle és apagada", "La luz del dongle está apagada", "The dongle light is off"]),
    ("c.cyan", ["cian", "cian", "cyan"]),
    ("s.bright", ["Brillantor", "Brillo", "Brightness"]),
    ("s.no_led", ["Firmware sense control de la llum: actualitza'l.", "Firmware sin control de la luz: actualízalo.", "Firmware has no light control: update it."]),
    ("c.green", ["verd", "verde", "green"]),
    ("c.red", ["vermell", "rojo", "red"]),
    ("c.orange", ["taronja", "naranja", "orange"]),
    ("c.blue", ["blau", "azul", "blue"]),
    ("c.purple", ["lila", "lila", "purple"]),
    ("c.yellow", ["groc", "amarillo", "yellow"]),
    ("c.white", ["blanc", "blanco", "white"]),
    ("s.ax_missing", ["Sense el permís d'Accessibilitat, Cmd+Tab i altres dreceres del sistema no arriben al servidor.", "Sin el permiso de Accesibilidad, Cmd+Tab y otros atajos del sistema no llegan al servidor.", "Without the Accessibility permission, Cmd+Tab and other system shortcuts don't reach the server."]),
    ("s.ax_open", ["Obrir Accessibilitat", "Abrir Accesibilidad", "Open Accessibility"]),
    ("s.kbd_title", ["Idioma del teclat del servidor", "Idioma del teclado del servidor", "Server keyboard layout"]),
    ("s.lang_title", ["Idioma de l'aplicació", "Idioma de la aplicación", "App language"]),
    ("s.info_mouse", ["ratolí: {0}", "ratón: {0}", "mouse: {0}"]),
    ("s.rel_bios", ["relatiu (BIOS)", "relativo (BIOS)", "relative (BIOS)"]),
    ("s.info_release", ["alliberar la captura: {0}", "soltar la captura: {0}", "release capture: {0}"]),
    ("s.info_link", ["enllaç: {0}", "enlace: {0}", "link: {0}"]),
    ("s.info_paste", ["enganxar el porta-retalls: {0}", "pegar el portapapeles: {0}", "paste clipboard: {0}"]),
    ("tr.ble_mock", ["BLE simulat", "BLE simulado", "simulated BLE"]),
    ("tr.serial", ["sèrie", "serie", "serial"]),
    ("h.no_chord", ["(sense drecera)", "(sin atajo)", "(no shortcut)"]),
    // ---- portapapeles
    ("cb.open", ["no s'ha pogut obrir el porta-retalls (el fa servir un altre programa?)", "no se pudo abrir el portapapeles (¿lo está usando otro programa?)", "couldn't open the clipboard (is another program using it?)"]),
    ("cb.files", ["el porta-retalls conté fitxers: només es tecleja text", "el portapapeles contiene archivos: solo se teclea texto", "the clipboard holds files: only text can be typed"]),
    ("cb.image", ["el porta-retalls conté una imatge: només es tecleja text", "el portapapeles contiene una imagen: solo se teclea texto", "the clipboard holds an image: only text can be typed"]),
    ("cb.no_text", ["el porta-retalls no conté text", "el portapapeles no contiene texto", "the clipboard has no text"]),
    ("cb.read", ["no s'ha pogut llegir el porta-retalls", "no se pudo leer el portapapeles", "couldn't read the clipboard"]),
    ("cb.lock", ["no s'ha pogut bloquejar el porta-retalls", "no se pudo bloquear el portapapeles", "couldn't lock the clipboard"]),
    ("cb.windows_only", ["Aquí no es pot llegir el porta-retalls: fes Ctrl+V sense capturar.", "Aquí no se puede leer el portapapeles: usa Ctrl+V sin capturar.", "The clipboard can't be read here: press Ctrl+V while not captured."]),
    // ---- Tools
    ("tl.tab_dongles", ["Dongles", "Dongles", "Dongles"]),
    ("dg.near", ["A prop", "Cerca", "Nearby"]),
    ("dg.searching", ["cercant dongles...", "buscando dongles...", "looking for dongles..."]),
    ("dg.none", ["No es veu cap RiotKVM. És endollat i amb llum?", "No se ve ningún RiotKVM. ¿Está enchufado y con luz?", "No RiotKVM in sight. Is it plugged in and lit?"]),
    ("dg.no_ble", ["La llista de dongles és per Bluetooth.", "La lista de dongles es por Bluetooth.", "The dongle list is over Bluetooth."]),
    ("dg.st_mine", ["Teu", "Tuyo", "Yours"]),
    ("dg.st_connected", ["Connectat", "Conectado", "Connected"]),
    ("dg.st_in_use", ["En ús per un altre equip", "En uso por otro equipo", "In use by another computer"]),
    ("dg.st_pairing", ["Per aparellar", "Para emparejar", "Ready to pair"]),
    ("dg.st_foreign", ["D'un altre", "De otro", "Someone else's"]),
    ("dg.st_legacy", ["Firmware antic", "Firmware antiguo", "Old firmware"]),
    ("dg.connect", ["Connecta", "Conectar", "Connect"]),
    ("dg.pair", ["Aparella", "Emparejar", "Pair"]),
    ("dg.forget", ["Oblida", "Olvidar", "Forget"]),
    ("dg.forget_tip", ["L'oblida en aquest equip; al dongle segueix sent propietari fins que el treguis.", "Lo olvida en este equipo; en el dongle sigues de propietario hasta que te quites.", "Forgets it on this computer; you stay an owner on the dongle until removed."]),
    ("dg.take_q", ["En ús per un altre equip: li treus?", "En uso por otro equipo: ¿quitárselo?", "In use by another computer: take it over?"]),
    ("dg.take_d", ["L'altre equip es desconnectarà i no hi tornarà sol.", "El otro equipo se desconectará y no volverá solo.", "The other computer will be disconnected and won't come back by itself."]),
    ("dg.take_yes", ["Sí, treu-l'hi", "Sí, quitárselo", "Yes, take it"]),
    ("dg.boot_help", ["Mantén BOOT 2,5 s per aparellar un altre equip", "Mantén BOOT 2,5 s para emparejar otro equipo", "Hold BOOT 2.5 s to pair another computer"]),
    ("dg.boot_foreign", ["Per fer-lo teu, mantén-ne BOOT 2,5 s.", "Para hacerlo tuyo, mantén su BOOT 2,5 s.", "To make it yours, hold its BOOT 2.5 s."]),
    ("dg.legacy_d", ["Sense propietaris ni xifrat: actualitza'l.", "Sin propietarios ni cifrado: actualízalo.", "No owners or encryption: update it."]),
    ("dg.pairing", ["Aparellant... (si ja té propietaris, mantén BOOT 2,5 s)", "Emparejando... (si ya tiene propietarios, mantén BOOT 2,5 s)", "Pairing... (if it already has owners, hold BOOT 2.5 s)"]),
    ("dg.paired", ["Aparellat amb {0}", "Emparejado con {0}", "Paired with {0}"]),
    ("dg.pair_failed", ["No s'ha aparellat: {0}", "No se ha emparejado: {0}", "Pairing failed: {0}"]),
    ("dg.took", ["Has tret el dongle a un altre equip", "Has quitado el dongle a otro equipo", "You took the dongle from another computer"]),
    ("dg.paired_unseen", ["Aparellats que no es veuen", "Emparejados que no se ven", "Paired, not in sight"]),
    ("dg.owners", ["Propietaris de {0}", "Propietarios de {0}", "Owners of {0}"]),
    ("dg.this_pc", ["aquest equip", "este equipo", "this computer"]),
    ("dg.remove", ["Treu", "Quitar", "Remove"]),
    ("dg.free", ["Allibera aquest dongle", "Liberar este dongle", "Release this dongle"]),
    ("dg.free_q", ["Deixaràs de ser-ne propietari: per tornar caldrà BOOT 2,5 s.", "Dejarás de ser su propietario: para volver hará falta BOOT 2,5 s.", "You'll stop being its owner: coming back needs BOOT 2.5 s."]),
    ("dg.free_yes", ["Sí, allibera'l", "Sí, liberarlo", "Yes, release it"]),
    ("dg.owners_loading", ["llegint propietaris...", "leyendo propietarios...", "reading owners..."]),
    ("dg.owners_err", ["no s'han pogut llegir: {0}", "no se pudieron leer: {0}", "couldn't read them: {0}"]),
    ("dg.insecure", ["Connexió sense xifrar: el firmware és antic, actualitza'l (pestanya Firmware).", "Conexión sin cifrar: el firmware es antiguo, actualízalo (pestaña Firmware).", "Unencrypted link: the firmware is old, update it (Firmware tab)."]),
    ("dg.secure", ["Connexió xifrada i autenticada", "Conexión cifrada y autenticada", "Encrypted, authenticated link"]),
    ("dg.offline", ["Sense connexió amb cap dongle.", "Sin conexión con ningún dongle.", "Not connected to any dongle."]),
    ("st.insecure", ["sense xifrar", "sin cifrar", "unencrypted"]),
    ("st.insecure_tip", ["El dongle té firmware anterior a 1.5.0: qualsevol a prop pot teclejar. Actualitza'l.", "El dongle tiene firmware anterior a 1.5.0: cualquiera cerca podría teclear. Actualízalo.", "The dongle runs firmware older than 1.5.0: anyone nearby could type. Update it."]),
    ("tl.tab_fw", ["Firmware", "Firmware", "Firmware"]),
    ("tl.tab_sd", ["microSD", "microSD", "microSD"]),
    ("tl.writing", ["escrivint: no desconnectis res (ja no es pot cancel·lar)", "escribiendo: no desenchufes nada (ya no se puede cancelar)", "writing: don't unplug anything (can't cancel now)"]),
    ("tl.details", ["detalls ({0})", "detalles ({0})", "details ({0})"]),
    ("tl.installed", ["Instal·lada", "Instalada", "Installed"]),
    ("tl.name", ["Nom", "Nombre", "Name"]),
    ("tl.name_offline", ["sense connexió", "sin conexión", "not connected"]),
    ("tl.name_old_fw", ["Cal firmware 1.3.0 o posterior per canviar-lo.", "Requiere firmware 1.3.0 o posterior para cambiarlo.", "Needs firmware 1.3.0 or later to rename it."]),
    ("tl.name_save", ["Desa", "Guardar", "Save"]),
    ("tl.name_rules", ["A-Z 0-9 . _ - (màx. 20)", "A-Z 0-9 . _ - (máx. 20)", "A-Z 0-9 . _ - (max. 20)"]),
    ("tl.checking", ["comprovant...", "comprobando...", "checking..."]),
    ("tl.published", ["Publicada", "Publicada", "Published"]),
    ("tl.querying", ["consultant GitHub...", "consultando GitHub...", "querying GitHub..."]),
    ("tl.no_release", ["encara no hi ha cap release publicada", "aún no hay ninguna release publicada", "no release published yet"]),
    ("tl.query_failed", ["no s'ha pogut consultar: {0}", "no se pudo consultar: {0}", "couldn't check: {0}"]),
    ("tl.check_again", ["Torna a comprovar", "Comprobar otra vez", "Check again"]),
    ("tl.versions", ["Firmware", "Firmware", "Firmware"]),
    ("tl.src_release_d", ["Verificada per SHA-256.", "Verificada por SHA-256.", "Verified by SHA-256."]),
    ("tl.src_file_d", ["No es comprova d'on ve.", "No se comprueba de dónde viene.", "Its origin isn't checked."]),
    ("tl.sd_intro_d", ["Arrenca en BIOS (també l'antiga) i UEFI. Les eines van a /Tools.", "Arranca en BIOS (también la antigua) y UEFI. Las herramientas van en /Tools.", "Boots on legacy BIOS and UEFI. Tools go in /Tools."]),
    ("tl.what", ["Què cal gravar", "Qué flashear", "What to flash"]),
    ("tl.src_release", ["L'última versió", "La última versión", "Latest version"]),
    ("tl.src_file", ["Un factory.bin propi", "Un factory.bin propio", "Your own factory.bin"]),
    ("tl.file_hint", ["ruta del .bin (o arrossega'l a la finestra)", "ruta del .bin (o arrástralo a la ventana)", ".bin path (or drop it on the window)"]),
    ("tl.file_warn", ["Només es comprova el xip. Usa un firmware de confiança.", "Solo se comprueba el chip. Usa un firmware de confianza.", "Only the chip is checked. Use trusted firmware."]),
    ("tl.port", ["Port", "Puerto", "Port"]),
    ("tl.port_auto", ["automàtic", "automático", "automatic"]),
    ("tl.rescan_tip", ["torna a cercar ports", "volver a buscar puertos", "rescan ports"]),
    ("tl.downgrade", ["Permet baixar de versió", "Permitir bajar de versión", "Allow downgrade"]),
    ("tl.dry_run", ["Simulació (no escriu res)", "Simulación (no escribe nada)", "Dry run (writes nothing)"]),
    ("tl.no_fw_pick_bin", ["no hi ha firmware publicat: tria un .bin propi", "no hay firmware publicado: elige un .bin propio", "no published firmware: pick your own .bin"]),
    ("tl.upgrade", ["hi ha una versió nova: {0} → {1}", "hay versión nueva: {0} → {1}", "new version: {0} → {1}"]),
    ("tl.same", ["ja la tens: pots reinstal·lar-la", "ya la tienes: puedes reinstalarla", "you already have it: you can reinstall"]),
    ("tl.older", ["la publicada és més antiga", "la publicada es más antigua", "the published one is older"]),
    ("tl.unknown", ["versió actual desconeguda: s'instal·larà la publicada", "versión actual desconocida: se instalará la publicada", "current version unknown: the published one will be installed"]),
    ("tl.pick_bin", ["tria el fitxer .bin", "elige el fichero .bin", "pick the .bin file"]),
    ("tl.boot_tip", ["Si el dongle no respon, el firmware pot estar trencat.", "Si el dongle no responde, el firmware puede estar roto.", "If the dongle doesn't respond, its firmware may be broken."]),
    ("tl.simulate", ["Simula la gravació", "Simular flasheo", "Simulate flash"]),
    ("tl.flash", ["Grava...", "Flashear...", "Flash..."]),
    ("tl.flash_warn", ["El dongle es reinicia en mode descàrrega i es reescriu tot.", "El dongle se reinicia en modo descarga y se reescribe todo.", "The dongle reboots into download mode and everything is rewritten."]),
    ("tl.yes_flash", ["Sí, grava", "Sí, flashear", "Yes, flash"]),
    ("tl.no", ["No", "No", "No"]),
    ("tl.job_dry", ["Simulació de la gravació", "Simulación del flasheo", "Flash dry run"]),
    ("tl.job_flash", ["Gravant el firmware", "Flasheando el firmware", "Flashing the firmware"]),
    ("tl.no_fw", ["no hi ha cap firmware publicat", "no hay firmware publicado", "no published firmware"]),
    ("tl.dry_ok", ["simulació correcta: no s'ha tocat el dongle (detalls a sota)", "simulación correcta: no se ha tocado el dongle (detalles abajo)", "dry run OK: the dongle wasn't touched (details below)"]),
    ("tl.flashed", ["gravat ({0}, {1} MB): el dongle arrenca amb fw={2}", "flasheado ({0}, {1} MB): el dongle arranca con fw={2}", "flashed ({0}, {1} MB): the dongle boots with fw={2}"]),
    ("tl.flashed_nover", ["gravat ({0}), però no confirma la versió: torna a connectar el dongle", "flasheado ({0}), pero no confirma la versión: vuelve a conectar el dongle", "flashed ({0}), but the version isn't confirmed: replug the dongle"]),
    ("tl.sd_intro", ["Instal·la Ventoy {0} a la SD. Esborra tot el disc.", "Instala Ventoy {0} en la SD. Borra todo el disco.", "Installs Ventoy {0} on the SD. Erases the whole disk."]),
    ("tl.sd_slow", ["Pel dongle la SD va a ~1 MB/s: copia les ISO amb un lector.", "Por el dongle la SD va a ~1 MB/s: copia las ISO con un lector.", "Through the dongle the SD runs at ~1 MB/s: copy ISOs with a reader."]),
    ("tl.sd_windows", ["Encara no funciona a Windows: usa macOS o Linux (o `riotkvm sd ventoy`).", "Aún no funciona en Windows: usa macOS o Linux (o `riotkvm sd ventoy`).", "Doesn't work on Windows yet: use macOS or Linux (or `riotkvm sd ventoy`)."]),
    ("tl.refresh_disks", ["Actualitza la llista de discos", "Actualizar lista de discos", "Refresh disk list"]),
    ("tl.no_disks", ["No hi ha discos. Posa el dongle en mode A o C, o usa un lector.", "No hay discos. Pon el dongle en modo A o C, o usa un lector.", "No disks found. Set the dongle to mode A or C, or use a reader."]),
    ("tl.unusable", ["no es pot fer servir: {0}", "no se puede usar: {0}", "can't be used: {0}"]),
    ("tl.pick_disk", ["Tria un disc.", "Elige un disco.", "Pick a disk."]),
    ("tl.contents", ["Contingut actual de {0} (es perdrà):", "Contenido actual de {0} (se perderá):", "Current contents of {0} (will be lost):"]),
    ("tl.odd_disk", ["Compte: no sembla ni el dongle ni un lector de targetes.", "Ojo: no parece ni el dongle ni un lector de tarjetas.", "Careful: this doesn't look like the dongle or a card reader."]),
    ("tl.copy_isos", ["Copia les teves ISO a la SD: instal·ladors a l'arrel, eines a /Tools.", "Copia tus ISOs a la SD: instaladores en la raíz, herramientas en /Tools.", "Copy your ISOs to the SD: installers at the root, tools in /Tools."]),
    ("tl.confirm", ["Per confirmar, escriu «{0}»:", "Para confirmar escribe «{0}»:", "To confirm, type \"{0}\":"]),
    ("tl.erase", ["Esborra {0} i escriu-hi Ventoy", "Borrar {0} y escribir Ventoy", "Erase {0} and write Ventoy"]),
    ("tl.admin", ["Demanarà la contrasenya d'administrador i ho verificarà.", "Pedirá la contraseña de administrador y lo verificará.", "Asks for the admin password, then verifies the write."]),
    ("tl.job_ventoy", ["Ventoy a {0}", "Ventoy en {0}", "Ventoy on {0}"]),
    ("tl.unmounting", ["desmuntant {0}", "desmontando {0}", "unmounting {0}"]),
    ("tl.asking", ["demanant permís per escriure al disc", "pidiendo permiso para escribir el disco", "asking for permission to write the disk"]),
    ("tl.ventoy_done", ["Ventoy {0} a punt a {1} ({2}).", "Ventoy {0} listo en {1} ({2}).", "Ventoy {0} ready on {1} ({2})."]),
    ("sh.stop", ["Atura l'agent", "Parar agente", "Stop agent"]),
    ("sh.stop_tip", ["Deixa anar les tecles i cancel·la el pendent ({0}).", "Suelta las teclas y cancela lo pendiente ({0}).", "Releases keys and cancels what's pending ({0})."]),
    ("sh.take", ["Pren el control", "Tomar control", "Take control"]),
    ("sh.give", ["Torna el control", "Devolver control", "Give control back"]),
    ("sh.give_tip", ["L'agent podrà tornar a teclejar i veure la pantalla.", "El agente podrá volver a teclear y ver la pantalla.", "The agent will be able to type and see the screen again."]),
    ("sh.private_tip", ["L'agent no veu ni actua, i no s'apunta res.", "El agente no ve ni actúa, y no se apunta nada.", "The agent can't see or act, and nothing is logged."]),
    ("s.tab_agents", ["Agents", "Agentes", "Agents"]),
    ("sh.private_title", ["Privacitat", "Privacidad", "Privacy"]),
    ("sh.private_now", ["Mode privat", "Modo privado", "Private mode"]),
    ("sh.private_short", ["Privat", "Privado", "Private"]),
    ("sh.start_private", ["Començar en mode privat", "Empezar en modo privado", "Start in private mode"]),
    ("sh.start_private_d", ["L'agent no veu res fins que li tornis el control.", "El agente no ve nada hasta que le devuelvas el control.", "The agent sees nothing until you give control back."]),
    ("sh.perm_title", ["Permisos", "Permisos", "Permissions"]),
    ("sh.private_on", ["Privat", "Privado", "Private"]),
    ("sh.history", ["Historial de l'agent", "Historial del agente", "Agent history"]),
    ("sh.empty", ["Encara no ha fet res.", "Aún no ha hecho nada.", "Nothing done yet."]),
    ("sh.how", ["Obre el Terminal amb Claude Code o Codex per connectar-ne un.", "Abre el Terminal con Claude Code o Codex para conectar uno.", "Open the Terminal with Claude Code or Codex to connect one."]),
    ("sh.setup", ["Connecta un agent", "Conectar un agente", "Connect an agent"]),
    ("sh.you", ["tu", "tú", "you"]),
    ("sh.ago", ["fa {0}", "hace {0}", "{0} ago"]),
    ("sh.forget", ["Oblida els permisos", "Olvidar permisos", "Forget permissions"]),
    ("sh.forget_tip", ["Tots els agents hauran de tornar a demanar permís.", "Todos los agentes tendrán que volver a pedir permiso.", "Every agent will have to ask for permission again."]),
    ("sh.ask_title", ["Permís per a un agent", "Permiso para un agente", "Agent permission"]),
    ("sh.ask", ["«{0}» vol controlar el servidor.", "«{0}» quiere controlar el servidor.", "\"{0}\" wants to control the server."]),
    ("sh.ask_what", ["Podrà teclejar, moure el ratolí i veure la pantalla. Pots aturar-lo quan vulguis.", "Podrá teclear, mover el ratón y ver la pantalla. Puedes pararlo cuando quieras.", "It can type, move the mouse and see the screen. Stop it any time."]),
    ("sh.allow", ["Permet ara", "Permitir ahora", "Allow now"]),
    ("sh.always", ["Permet sempre", "Permitir siempre", "Always allow"]),
    ("sh.deny", ["Denega", "Denegar", "Deny"]),
    ("sh.other", ["Un altre procés ja usa el dongle: els agents no es poden connectar.", "Otro proceso ya usa el dongle: los agentes no pueden conectarse.", "Another process already uses the dongle: agents can't connect."]),
    ("sh.err", ["Els agents no funcionen aquí: {0}", "Los agentes no funcionan aquí: {0}", "Agents don't work here: {0}"]),
    ("b.capture", ["Captura", "Capturar", "Capture"]),
    ("b.release", ["Allibera", "Soltar", "Release"]),
    ("b.take", ["Pren el control", "Tomar control", "Take control"]),
    ("b.nolink", ["Sense enllaç", "Sin enlace", "No link"]),
    ("tip.capture_t", ["Abordar el servidor", "Abordar el servidor", "Board the server"]),
    ("tip.capture_d", ["Tot el que facis va al servidor. També un clic a la imatge.", "Todo lo que hagas va al servidor. También un clic en la imagen.", "Everything you do goes to the server. A click on the image works too."]),
    ("tip.esc_note", ["per alliberar", "para soltar", "to release"]),
    ("tip.release_t", ["Alliberar el servidor", "Soltar el servidor", "Release the server"]),
    ("tip.release_d", ["Torna el teclat i el ratolí a aquest ordinador.", "Devuelve el teclado y el ratón a este ordenador.", "Gives keyboard and mouse back to this computer."]),
    ("tip.shortcut", ["drecera", "atajo", "shortcut"]),
    ("tip.take_t", ["Prendre el control", "Tomar el control", "Take control"]),
    ("tip.take_d", ["Pausa l'agent i et deixa el teclat i el ratolí.", "Pausa al agente y te deja el teclado y el ratón.", "Pauses the agent and gives you the keyboard and mouse."]),
    ("tip.stop_note", ["aturar l'agent del tot", "parar al agente del todo", "stop the agent completely"]),
    ("tip.nolink_t", ["Sense enllaç amb el dongle", "Sin enlace con el dongle", "No link to the dongle"]),
    ("tip.nolink_d", ["Hi ha vídeo, però el dongle no respon. Mira que tingui llum.", "Hay vídeo, pero el dongle no responde. Mira que tenga luz.", "There's video, but the dongle doesn't respond. Check its light."]),
    ("tip.mode_t", ["Mode del dongle", "Modo del dongle", "Dongle mode"]),
    ("tip.mode_d", ["Clic per canviar el mode.", "Clic para cambiar el modo.", "Click to change the mode."]),
    ("tip.keys", ["Escriu una combinació (ctrl+alt+supr, f12…) o tria'n una.", "Escribe una combinación (ctrl+alt+supr, f12…) o elige una.", "Type a combo (ctrl+alt+del, f12…) or pick one."]),
    ("tip.paste", ["Tecleja al servidor el text enganxat, amb el seu layout.", "Teclea en el servidor el texto pegado, con su distribución.", "Types the pasted text, using the server's layout."]),
    ("tip.paste_note", ["enganxa el porta-retalls", "pega el portapapeles", "types the clipboard"]),
    ("tip.video", ["Capturadora i resolució. Si no arriba imatge, torna a cercar aquí.", "Capturadora y resolución. Si no llega imagen, vuelve a buscar aquí.", "Capture card and resolution. No picture? Look again here."]),
    ("tip.eyes_link", ["Dongle connectat: els ulls en verd.", "Dongle conectado: los ojos en verde.", "Dongle connected: green eyes."]),
    ("tip.eyes_agent", ["Mana l'agent: els ulls en vermell.", "Manda el agente: los ojos en rojo.", "The agent is in control: red eyes."]),
    ("tip.eyes_off", ["Sense dongle: ulls apagats.", "Sin dongle: ojos apagados.", "No dongle: eyes off."]),
    ("top.term", ["Terminal", "Terminal", "Terminal"]),
    ("tip.term", ["Una shell o un agent connectat a RiotKVM. Aquí el teclat no va al servidor.", "Una shell o un agente conectado a RiotKVM. Aquí el teclado no va al servidor.", "A shell or an agent connected to RiotKVM. Keys typed here don't reach the server."]),
    ("mcp.title", ["MCP de RiotKVM", "MCP de RiotKVM", "RiotKVM MCP"]),
    ("mcp.check", ["Comprovar", "Comprobar", "Check"]),
    ("mcp.tip", ["Mira si Claude Code i Codex tenen aquesta versió: {0}", "Mira si Claude Code y Codex tienen esta versión: {0}", "Checks if Claude Code and Codex have this version: {0}"]),
    ("mcp.checking", ["comprovant...", "comprobando...", "checking..."]),
    ("mcp.nocli", ["no instal·lat en aquest equip", "no instalado en este equipo", "not installed on this computer"]),
    ("mcp.missing", ["sense el MCP", "sin el MCP", "MCP not set up"]),
    ("mcp.ok", ["actiu, d'aquesta versió", "activo, de esta versión", "active, this build"]),
    ("mcp.other", ["apunta a una altra còpia: {0}", "apunta a otra copia: {0}", "points to another copy: {0}"]),
    ("mcp.broken", ["apunta a un fitxer que ja no hi és: {0}", "apunta a un fichero que ya no está: {0}", "points to a missing file: {0}"]),
    ("mcp.failed", ["no s'ha pogut: {0}", "no se ha podido: {0}", "failed: {0}"]),
    ("mcp.install", ["Instal·lar", "Instalar", "Install"]),
    ("mcp.update", ["Actualitzar", "Actualizar", "Update"]),
    ("mcp.install_d", ["Registra riotkvm a {0} ({1}). Reinicia les sessions obertes.", "Registra riotkvm en {0} ({1}). Reinicia las sesiones abiertas.", "Registers riotkvm in {0} ({1}). Restart open sessions."]),
    ("s.tab_term", ["Terminal", "Terminal", "Terminal"]),
    ("tm.settings", ["Ajustos del terminal", "Ajustes del terminal", "Terminal settings"]),
    ("tm.settings_d", ["Què s'obre, permís, mida de lletra i MCP.", "Qué se abre, permiso, tamaño de letra y MCP.", "What opens, permission, font size and MCP."]),
    ("tm.profile", ["Què s'obre", "Qué se abre", "What opens"]),
    ("tm.font", ["Mida de la lletra", "Tamaño de letra", "Font size"]),
    ("tm.font_d", ["També amb ⌘+ / ⌘− / ⌘0 (Ctrl a Linux i Windows).", "También con ⌘+ / ⌘− / ⌘0 (Ctrl en Linux y Windows).", "Also ⌘+ / ⌘− / ⌘0 (Ctrl on Linux and Windows)."]),
    ("up.title", ["Versions", "Versiones", "Versions"]),
    ("up.current", ["Aquest client: {0}", "Este cliente: {0}", "This client: {0}"]),
    ("up.checking", ["Mirant la darrera versió a GitHub...", "Mirando la última versión en GitHub...", "Checking the latest release on GitHub..."]),
    ("up.never", ["Encara no s'ha comprovat.", "Aún no se ha comprobado.", "Not checked yet."]),
    ("up.failed", ["No s'ha pogut comprovar: {0}", "No se ha podido comprobar: {0}", "Couldn't check: {0}"]),
    ("up.uptodate", ["Al dia (la darrera és {0}).", "Al día (la última es {0}).", "Up to date (latest is {0})."]),
    ("up.available", ["RiotKVM {0} disponible", "RiotKVM {0} disponible", "RiotKVM {0} available"]),
    ("up.chip", ["Nova versió {0}", "Nueva versión {0}", "New version {0}"]),
    ("up.chip_d", ["Obre Ajustos › Info per actualitzar.", "Abre Ajustes › Info para actualizar.", "Opens Settings › Info to update."]),
    ("up.install", ["Actualitzar i reiniciar", "Actualizar y reiniciar", "Update and restart"]),
    ("up.install_d", ["Baixa i verifica la nova versió, substitueix l'app i la torna a obrir.", "Descarga y verifica la nueva versión, sustituye la app y la vuelve a abrir.", "Downloads and verifies the new version, replaces the app and reopens it."]),
    ("up.starting", ["Començant...", "Empezando...", "Starting..."]),
    ("up.install_failed", ["No s'ha pogut actualitzar: {0}", "No se ha podido actualizar: {0}", "Update failed: {0}"]),
    ("up.no_asset", ["La release no porta el paquet d'aquest sistema.", "La release no trae el paquete de este sistema.", "The release has no package for this system."]),
    ("up.no_sha", ["El paquet no té suma SHA-256 publicada: no s'instal·la sol.", "El paquete no tiene suma SHA-256 publicada: no se instala solo.", "The package has no published SHA-256: it won't install by itself."]),
    ("up.manual", ["En aquest sistema s'instal·la a mà (paquet del sistema).", "En este sistema se instala a mano (paquete del sistema).", "On this system it's installed by hand (system package)."]),
    ("up.open", ["Obrir la descàrrega", "Abrir la descarga", "Open the download"]),
    ("up.fw_new", ["Firmware del dongle: {0} disponible (té {1}). Es grava a Dongle.", "Firmware del dongle: {0} disponible (tiene {1}). Se flashea en Dongle.", "Dongle firmware: {0} available (has {1}). Flash it in Dongle."]),
    ("up.fw_ok", ["Firmware del dongle al dia ({0}).", "Firmware del dongle al día ({0}).", "Dongle firmware up to date ({0})."]),
    ("up.fw_unknown", ["Firmware publicat: {0} (connecta el dongle per comparar).", "Firmware publicado: {0} (conecta el dongle para comparar).", "Published firmware: {0} (connect the dongle to compare)."]),
    ("up.fw_none", ["La darrera release no porta firmware.", "La última release no trae firmware.", "The latest release has no firmware."]),
    ("up.fw_chip", ["Firmware {0}", "Firmware {0}", "Firmware {0}"]),
    ("up.fw_chip_d", ["Té {0}, hi ha la {1}. Es grava a Dongle.", "Tiene {0}, hay la {1}. Se flashea en Dongle.", "It has {0}; {1} is out. Flash it in Dongle."]),
    ("up.check", ["Comprovar ara", "Comprobar ahora", "Check now"]),
    ("up.auto", ["Mirar en obrir i cada 6 h", "Mirar al abrir y cada 6 h", "Check on open and every 6 h"]),
    ("tm.shell", ["Shell", "Shell", "Shell"]),
    ("tm.custom", ["Altre", "Otro", "Other"]),
    ("tm.shell_d", ["La teva shell, amb riotkvm d'aquesta versió.", "Tu shell, con riotkvm de esta versión.", "Your shell, with this build's riotkvm."]),
    ("tm.claude_d", ["Claude Code amb el MCP de RiotKVM.", "Claude Code con el MCP de RiotKVM.", "Claude Code with the RiotKVM MCP."]),
    ("tm.codex_d", ["Codex amb el MCP de RiotKVM.", "Codex con el MCP de RiotKVM.", "Codex with the RiotKVM MCP."]),
    ("tm.custom_d", ["Qualsevol ordre; pot fer servir riotkvm o riotkvm-mcp.", "Cualquier orden; puede usar riotkvm o riotkvm-mcp.", "Any command; it can use riotkvm or riotkvm-mcp."]),
    ("tm.custom_hint", ["ordre, p. ex. aider --model ...", "orden, p. ej. aider --model ...", "command, e.g. aider --model ..."]),
    ("tm.custom_empty", ["Escriu l'ordre que vols obrir.", "Escribe la orden que quieres abrir.", "Type the command to open."]),
    ("tm.open", ["Obrir {0}", "Abrir {0}", "Open {0}"]),
    ("tm.restart", ["Reiniciar", "Reiniciar", "Restart"]),
    ("tm.restart_d", ["Tanca la sessió d'ara i n'obre una de nova.", "Cierra la sesión actual y abre una nueva.", "Closes the current session and opens a new one."]),
    ("tm.trust", ["Confiar en aquest terminal", "Confiar en este terminal", "Trust this terminal"]),
    ("tm.trust_d", ["No demana permís mentre la finestra sigui oberta.", "No pide permiso mientras la ventana esté abierta.", "No permission prompts while this window is open."]),
    ("tm.no_share", ["Aquesta finestra no comparteix el dongle: l'agent no el veurà.", "Esta ventana no comparte el dongle: el agente no lo verá.", "This window isn't sharing the dongle: the agent won't see it."]),
    ("tm.err", ["No s'ha pogut obrir: {0}", "No se ha podido abrir: {0}", "Couldn't open: {0}"]),
    ("tm.exited", ["Procés acabat ({0})", "Proceso terminado ({0})", "Process ended ({0})"]),
    ("tip.settings", ["Ratolí, tema, teclat, llum, idioma i terminal.", "Ratón, tema, teclado, luz, idioma y terminal.", "Mouse, theme, keyboard, light, language and terminal."]),
    ("tip.repeat", ["Prem la tecla cada interval, per entrar a la BIOS o al menú.", "Pulsa la tecla cada intervalo, para entrar en la BIOS o el menú.", "Presses the key on a timer, to reach the BIOS or boot menu."]),
    ("md.c_t", ["Full", "Full", "Full"]),
    ("md.c_d", ["Teclat, ratolí i microSD.", "Teclado, ratón y microSD.", "Keyboard, mouse and microSD."]),
    ("md.b_t", ["Només HID", "Solo HID", "HID only"]),
    ("md.b_d", ["Teclat i ratolí, sense la microSD (Boarding).", "Teclado y ratón, sin la microSD (Boarding).", "Keyboard and mouse, no microSD (Boarding)."]),
    ("md.a_t", ["Només SD", "Solo SD", "SD only"]),
    ("md.a_d", ["La microSD com a pendrive, sense teclat ni ratolí (Cargo).", "La microSD como pendrive, sin teclado ni ratón (Cargo).", "The microSD as a USB stick, no keyboard or mouse (Cargo)."]),
    ("md.ask_title", ["Canviar el mode del dongle", "Cambiar el modo del dongle", "Change the dongle mode"]),
    ("md.ask", ["Canviar a {0}?", "¿Cambiar a {0}?", "Switch to {0}?"]),
    ("md.lose_hid", ["El dongle es reinicia: el servidor perd teclat i ratolí uns segons.", "El dongle se reinicia: el servidor pierde teclado y ratón unos segundos.", "The dongle restarts: the server loses keyboard and mouse for a few seconds."]),
    ("md.lose_sd", ["El dongle es reinicia: el servidor deixa de veure la microSD. No ho facis si hi arrenca o s'instal·la.", "El dongle se reinicia: el servidor deja de ver la microSD. No lo hagas si arranca o se instala desde ella.", "The dongle restarts: the server stops seeing the microSD. Don't if it boots or installs from it."]),
    ("md.lose_none", ["El dongle es reinicia: el servidor perd teclat, ratolí i microSD uns segons.", "El dongle se reinicia: el servidor pierde teclado, ratón y microSD unos segundos.", "The dongle restarts: the server loses keyboard, mouse and microSD for a few seconds."]),
    ("md.do", ["Canvia a {0}", "Cambiar a {0}", "Switch to {0}"]),
    ("md.sent", ["canviant a {0}: el dongle es reinicia", "cambiando a {0}: el dongle se reinicia", "switching to {0}: the dongle restarts"]),
    ("top.mode_none", ["Sense dongle", "Sin dongle", "No dongle"]),
    ("m.auto", ["Auto", "Auto", "Auto"]),
    ("m.auto_t", ["Ratolí automàtic", "Ratón automático", "Automatic mouse"]),
    ("m.auto_d", ["Absolut normalment; relatiu a la BIOS.", "Absoluto normalmente; relativo en la BIOS.", "Absolute normally; relative in the BIOS."]),
    ("m.abs_t", ["Ratolí absolut", "Ratón absoluto", "Absolute mouse"]),
    ("m.abs_d", ["El punter salta on fas clic. El normal en un escriptori.", "El puntero salta donde haces clic. Lo normal en un escritorio.", "The pointer jumps where you click. Normal on a desktop."]),
    ("m.rel_t", ["Ratolí relatiu", "Ratón relativo", "Relative mouse"]),
    ("m.rel_d", ["Mou com un ratolí de veritat: per a BIOS i instal·ladors.", "Mueve como un ratón real: para BIOS e instaladores.", "Moves like a real mouse: for BIOS and installers."]),
    ("n.mouse", ["ratolí: {0}", "ratón: {0}", "mouse: {0}"]),
    ("n.mouse_auto_bios", ["BIOS detectada: el ratolí passa a relatiu", "BIOS detectada: el ratón pasa a relativo", "BIOS detected: mouse switched to relative"]),
    ("n.mouse_auto_abs", ["fora de la BIOS: el ratolí torna a absolut", "fuera de la BIOS: el ratón vuelve a absoluto", "out of the BIOS: mouse back to absolute"]),
    ("nav.keys", ["Tecles", "Teclas", "Keys"]),
    ("nav.keys_t", ["Enviar tecles", "Enviar teclas", "Send keys"]),
    ("pal.hint", ["ctrl+alt+supr, f12, tty2…", "ctrl+alt+supr, f12, tty2…", "ctrl+alt+del, f12, tty2…"]),
    ("pal.keys", ["↵ envia · esc tanca", "↵ enviar · esc cerrar", "↵ send · esc close"]),
    ("pal.raw", ["↵ envia «{0}» tal qual", "↵ envía «{0}» tal cual", "↵ sends «{0}» as typed"]),
    ("pal.repeat", ["repetir", "repetir", "repeat"]),
    ("paste.clip_t", ["Enganxar el porta-retalls", "Pegar el portapapeles", "Paste the clipboard"]),
    ("pw.text", ["Text", "Texto", "Text"]),
    ("pw.hint", ["enganxa o escriu aquí…", "pega o escribe aquí…", "paste or type here…"]),
    ("pw.by_layout_t", ["Text", "Texto", "Text"]),
    ("pw.by_layout_d", ["Amb la distribució del teclat del servidor.", "Con la distribución del teclado del servidor.", "Using the server's keyboard layout."]),
    ("pw.physical_t", ["Tecles físiques", "Teclas físicas", "Physical keys"]),
    ("pw.physical_d", ["Posició US, per a la BIOS.", "Posición US, para la BIOS.", "US positions, for the BIOS."]),
    ("pw.per_key", ["{0} ms per tecla", "{0} ms por tecla", "{0} ms per key"]),
    ("pw.how", ["Com es tecleja", "Cómo se teclea", "How it's typed"]),
    ("cp.badge", ["Atenció", "Atención", "Heads up"]),
    ("s.tab_look", ["Aparença", "Apariencia", "Appearance"]),
    ("s.look_title", ["Tema", "Tema", "Theme"]),
    ("s.mouse_title", ["Ratolí", "Ratón", "Mouse"]),
    ("th.hacker", ["Hacker", "Hacker", "Hacker"]),
    ("th.hacker_d", ["Fòsfor sobre negre, com la pantalla del dongle.", "Fósforo sobre negro, como la pantalla del dongle.", "Phosphor on black, like the dongle's screen."]),
    ("th.light", ["Clar", "Claro", "Light"]),
    ("th.light_d", ["Blanc i gris fred, blau d'acció. Per al dia.", "Blanco y gris frío, azul de acción. Para el día.", "White and cool grey, blue for actions. For daytime."]),
    ("th.dark", ["Fosc", "Oscuro", "Dark"]),
    ("th.dark_d", ["La mateixa paleta en grafit. Per a la nit.", "La misma paleta en grafito. Para la noche.", "The same palette in graphite. For night use."]),
    ("sh.off", ["Aquesta finestra no comparteix el dongle amb agents.", "Esta ventana no comparte el dongle con agentes.", "This window isn't sharing the dongle with agents."]),
    ("sh.ask_badge", ["Permís", "Permiso", "Permission"]),
    ("st.chain_t", ["Cadena d'enllaç", "Cadena de enlace", "Link chain"]),
    ("st.chain_d", ["Del Mac al servidor. El punt apagat marca on es talla.", "Del Mac al servidor. El punto apagado marca dónde se corta.", "From this Mac to the server. A dark dot marks the break."]),
    ("st.sd_tip", ["La microSD del dongle (modes A i C).", "La microSD del dongle (modos A y C).", "The dongle's microSD (modes A and C)."]),
    ("st.leds_tip", ["Llums del teclat del servidor.", "Luces del teclado del servidor.", "The server keyboard's lights."]),
    ("bar.ping", ["enllaç {0} ms", "enlace {0} ms", "link {0} ms"]),
    ("st.retry", ["reintent {0}", "reintento {0}", "retry {0}"]),
    ("st.sd_none", ["sd sense targeta", "sd sin tarjeta", "sd no card"]),
    ("tab.free", ["Lliure", "Libre", "Free"]),
    ("tab.free_sub", ["fes clic a la imatge per capturar", "clic en la imagen para capturar", "click the image to capture"]),
    ("tab.captured", ["Capturat", "Capturado", "Captured"]),
    ("tab.captured_sub", ["{0} · ratolí {1}", "{0} · ratón {1}", "{0} · mouse {1}"]),
    ("tab.release", ["alliberar", "soltar", "release"]),
    ("tab.agent", ["{0} al comandament", "{0} al mando", "{0} in control"]),
    ("tab.last", ["última: {0}", "última: {0}", "last: {0}"]),
    ("tab.stopped", ["Agent aturat", "Agente parado", "Agent stopped"]),
    ("tab.stopped_sub", ["no farà res fins que li tornis el control", "no hará nada hasta que le devuelvas el control", "won't do anything until you hand control back"]),
    ("tab.you", ["Tens el control", "Tienes el control", "You're in control"]),
    ("tab.you_sub", ["l'agent espera el seu torn", "el agente espera su turno", "the agent is waiting its turn"]),
    ("tab.nolink", ["Sense enllaç", "Sin enlace", "No link"]),
    ("tab.retry", ["reintent {0}: {1}", "reintento {0}: {1}", "retry {0}: {1}"]),
    ("tab.connecting", ["connectant…", "conectando…", "connecting…"]),
    ("tab.searching", ["buscant el dongle ({0})", "buscando el dongle ({0})", "looking for the dongle ({0})"]),
    ("vid.black", ["Hi ha senyal, però la imatge és negra", "Llega señal, pero la imagen es negra", "Signal, but the picture is black"]),
    ("vid.black_d", ["Pot ser la BIOS o una pantalla en repòs. Prem Maj per despertar-la.", "Puede ser la BIOS o una pantalla en reposo. Pulsa Mayús para despertarla.", "It may be the BIOS or a sleeping screen. Press Shift to wake it."]),
    ("vid.blind", ["El teclat funciona igualment: pots capturar i escriure a cegues.", "El teclado funciona igual: puedes capturar y escribir a ciegas.", "The keyboard still works: you can capture and type blind."]),
    ("w.close", ["Tancar", "Cerrar", "Close"]),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Marcadores `{n}` de una plantilla, ordenados.
    fn marks(s: &str) -> Vec<usize> {
        let mut v = Vec::new();
        let mut rest = s;
        while let Some(i) = rest.find('{') {
            rest = &rest[i + 1..];
            if let Some(j) = rest.find('}') {
                if let Ok(n) = rest[..j].parse() {
                    v.push(n);
                }
            }
        }
        v.sort();
        v
    }

    /// Topes de longitud por tipo de texto: nombres de botón, pestaña o chip cortos; el resto, una o dos líneas.
    #[test]
    fn texts_stay_short() {
        // datos técnicos o detalle que solo sale al pasar el ratón
        const LONG_OK: &[&str] = &["bar.stats", "tl.sd_intro_d"];
        for (k, v) in TEXTS {
            for s in v.iter() {
                let n = s.chars().count();
                let label = ["top.", "s.tab_", "tl.tab_", "b.", "nav.", "th."].iter().any(|p| k.starts_with(p)) && !k.ends_with("_d") && !k.ends_with("_tip");
                if label {
                    assert!(n <= 24, "{k}: nombre de {n} caracteres (máx. 24): {s}");
                } else if !LONG_OK.contains(k) {
                    assert!(n <= 112, "{k}: texto de {n} caracteres (máx. 112): {s}");
                }
            }
        }
    }

    #[test]
    fn every_key_has_three_languages_and_same_placeholders() {
        let mut seen = std::collections::HashSet::new();
        for (k, v) in TEXTS {
            assert!(seen.insert(*k), "clave repetida: {k}");
            for (i, s) in v.iter().enumerate() {
                assert!(!s.trim().is_empty(), "{k}: falta el texto en {}", Lang::ALL[i].code());
                assert_eq!(marks(s), marks(v[1]), "{k}: marcadores distintos en {}", Lang::ALL[i].code());
            }
        }
    }

    /// Todo el código de la GUI salvo esta tabla (`every_source_is_listed` comprueba que no falta ninguno).
    const SOURCES: &[(&str, &str)] = &[
        ("app.rs", include_str!("app.rs")),
        ("app/drawer.rs", include_str!("app/drawer.rs")),
        ("app/input.rs", include_str!("app/input.rs")),
        ("app/prefs.rs", include_str!("app/prefs.rs")),
        ("app/statusbar.rs", include_str!("app/statusbar.rs")),
        ("app/topbar.rs", include_str!("app/topbar.rs")),
        ("app/video_view.rs", include_str!("app/video_view.rs")),
        ("clip.rs", include_str!("clip.rs")),
        ("dlog.rs", include_str!("dlog.rs")),
        ("dongles.rs", include_str!("dongles.rs")),
        ("hook.rs", include_str!("hook.rs")),
        ("hook/mac.rs", include_str!("hook/mac.rs")),
        ("icons.rs", include_str!("icons.rs")),
        ("kit.rs", include_str!("kit.rs")),
        ("main.rs", include_str!("main.rs")),
        ("mcpinst.rs", include_str!("mcpinst.rs")),
        ("settings.rs", include_str!("settings.rs")),
        ("share.rs", include_str!("share.rs")),
        ("term.rs", include_str!("term.rs")),
        ("termpanel.rs", include_str!("termpanel.rs")),
        ("theme.rs", include_str!("theme.rs")),
        ("tools.rs", include_str!("tools.rs")),
        ("updates.rs", include_str!("updates.rs")),
    ];

    /// `SOURCES` recoge todos los `.rs` de `src/`: un módulo nuevo que no se añada dejaría sus claves sin comprobar.
    #[test]
    fn every_source_is_listed() {
        fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, base, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        walk(&src, &src, &mut found);
        for f in found.iter().filter(|f| *f != "i18n.rs") {
            assert!(SOURCES.iter().any(|(n, _)| n == f), "falta src/{f} en i18n::tests::SOURCES");
        }
    }

    /// Toda clave usada con `t("...")` o `tf!("...")` en el código de la GUI existe en la tabla.
    #[test]
    fn every_used_key_exists() {
        let mut n = 0;
        for (_, src) in SOURCES {
            for pat in ["t(\"", "tf!(\""] {
                let mut from = 0;
                while let Some(i) = src[from..].find(pat).map(|i| i + from) {
                    from = i + pat.len();
                    let prev = src[..i].chars().next_back();
                    if prev.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                        continue; // hint_text(", .on_hover_text("... no son llamadas a t()
                    }
                    let key = &src[from..from + src[from..].find('"').unwrap()];
                    assert!(table().contains_key(key), "falta la clave {key:?} en i18n::TEXTS");
                    n += 1;
                }
            }
        }
        assert!(n > 100, "solo {n} usos de t()/tf!: ¿ha cambiado la sintaxis?");
    }

    /// Y al revés: toda clave de la tabla sale en el código (como literal `"clave"`, que cubre también las que se
    /// pasan por tablas o variables antes de llegar a `t()`/`t_or()`). Una clave que nadie usa es texto muerto.
    #[test]
    fn every_key_is_used() {
        let unused: Vec<&str> = TEXTS.iter().map(|(k, _)| *k).filter(|k| !SOURCES.iter().any(|(_, src)| src.contains(&format!("\"{k}\"")))).collect();
        assert!(unused.is_empty(), "claves sin usar en i18n::TEXTS: {unused:?}");
    }

    #[test]
    fn fill_and_tags() {
        assert_eq!(fill("{1} y {0} {x} {", &[&"a", &2]), "2 y a {x} {");
        assert_eq!(fill("{10}-{1}", &[&0, &1, &2, &3, &4, &5, &6, &7, &8, &9, &"diez"]), "diez-1");
        assert_eq!(Lang::from_tag("ca-ES@valencia"), Some(Lang::Ca));
        assert_eq!(Lang::from_tag("en_US.UTF-8"), Some(Lang::En));
        assert_eq!(Lang::from_tag("es"), Some(Lang::Es));
        assert_eq!(Lang::from_tag("fr-FR"), None);
        for l in Lang::ALL {
            assert_eq!(Lang::from_tag(l.code()), Some(l));
        }
    }
}
