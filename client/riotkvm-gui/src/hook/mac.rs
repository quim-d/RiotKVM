//! macOS: `CGEventTap` activo en la entrada HID (antes que el conmutador de apps, Spotlight, Mission Control...).
//!
//! Con la captura activa y RiotKVM como app activa, cada keyDown/keyUp/flagsChanged se traduce a uso HID, se
//! manda como `Cmd::Key` y se TRAGA (el callback devuelve NULL): el sistema no lo ve. Sin captura pasa todo.
//! Necesita el permiso de Accesibilidad; sin él `install` devuelve `false` y sigue la vía de eventos de ventana.
//! No se ven las teclas mientras otra app tiene activada la «entrada segura» (campos de contraseña) ni las
//! teclas multimedia/brillo (eventos NX_SYSDEFINED, no son de teclado).
//!
//! El callback solo traduce y hace un `mpsc::send`: si tarda, macOS desactiva el tap (se reactiva al momento).

use super::PasteChord;
use riotkvm_core::session::Cmd;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU16, AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::OnceLock;

static CAPTURED: AtomicBool = AtomicBool::new(false);
static CHORD: AtomicBool = AtomicBool::new(false);
// keycode + 1 cuyo "soltar" hay que tragarse tras un atajo local (F12 del escape, V/Insert del pegado); 0 = ninguno
static EATEN: AtomicU16 = AtomicU16::new(0);
static PASTE: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);
// mientras teclea el portapapeles: se traga todo (no se mezcla con el pegado) y Esc cancela
static BLOCKED: AtomicBool = AtomicBool::new(false);
static PASTE_CHORD: AtomicU8 = AtomicU8::new(1);
static DEBUG: AtomicBool = AtomicBool::new(false);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static PORT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
// último tipo de teclado visto (bit 15: ya calculado, bit 8: ISO, bits 0..7: tipo)
static KBD: AtomicU16 = AtomicU16::new(0);
static TX: OnceLock<Sender<Cmd>> = OnceLock::new();
static REPAINT: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

const URL_AX: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

// tipos de evento y campos de CGEvent
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const FLAGS_CHANGED: u32 = 12;
const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
const FIELD_KEYCODE: u32 = 9;
const FIELD_KBD_TYPE: u32 = 10;

// teclas (kVK_*) con trato propio
const KC_F12: u16 = 0x6F;
const KC_ESC: u16 = 0x35;
const KC_CAPS: u16 = 0x39;

// flags de CGEvent: genéricos y por lado (NX_DEVICE*KEYMASK)
const F_SHIFT: u64 = 0x2_0000;
const F_CTRL: u64 = 0x4_0000;
const F_ALT: u64 = 0x8_0000;
const F_CMD: u64 = 0x10_0000;
const F_DEVICE: u64 = 0x01 | 0x02 | 0x04 | 0x08 | 0x10 | 0x20 | 0x40 | 0x2000;

type Ref = *mut c_void;
type TapCallback = unsafe extern "C" fn(Ref, u32, Ref, Ref) -> Ref;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, callback: TapCallback, info: Ref) -> Ref;
    fn CGEventTapEnable(tap: Ref, enable: bool);
    fn CGEventGetIntegerValueField(event: Ref, field: u32) -> i64;
    fn CGEventGetFlags(event: Ref) -> u64;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFMachPortCreateRunLoopSource(alloc: *const c_void, port: Ref, order: isize) -> Ref;
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopAddSource(rl: Ref, source: Ref, mode: *const c_void);
    fn CFRunLoopRun();
    fn CFDictionaryCreate(alloc: *const c_void, keys: *const *const c_void, values: *const *const c_void, n: isize, kcb: *const c_void, vcb: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
    static kCFRunLoopCommonModes: *const c_void;
    static kCFBooleanTrue: *const c_void;
    // estructuras de callbacks: solo se usa su dirección
    static kCFTypeDictionaryKeyCallBacks: [usize; 6];
    static kCFTypeDictionaryValueCallBacks: [usize; 5];
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn KBGetLayoutType(keyboard_type: i16) -> u32;
}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const std::ffi::c_char) -> Ref;
    fn sel_registerName(name: *const std::ffi::c_char) -> Ref;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> Ref;
    fn objc_autoreleasePoolPop(pool: Ref);
}

pub fn set_captured(on: bool) {
    super::clear_down();
    CAPTURED.store(on, Relaxed);
}

pub fn set_paste_chord(c: PasteChord) {
    PASTE_CHORD.store(c.code(), Relaxed);
}

/// Bloquea el reenvío (pegado en curso): el tap traga todo y solo Esc (cancelar) y el atajo de escape actúan.
pub fn set_blocked(on: bool) {
    BLOCKED.store(on, Relaxed);
}

/// `true` una vez si se pulsó el atajo local de pegar el portapapeles.
pub fn take_paste() -> bool {
    PASTE.swap(false, Relaxed)
}

/// `true` una vez si se pulsó Esc durante un pegado (cancelar).
pub fn take_cancel() -> bool {
    CANCEL.swap(false, Relaxed)
}

/// `true` una vez si el tap liberó la captura por el atajo de escape.
pub fn take_chord_release() -> bool {
    CHORD.swap(false, Relaxed)
}

/// Falta el permiso de Accesibilidad (sin él no se puede tragar teclas del sistema).
/// (pruebas/capturas) RIOTKVM_HOOK_NOAX=1 hace como si faltara.
pub fn permission_missing() -> bool {
    riotkvm_core::config::env_os("HOOK_NOAX").is_some() || unsafe { AXIsProcessTrusted() == 0 }
}

/// Aviso del sistema que añade la app a Privacidad › Accesibilidad, y abre esa página de Configuración.
pub fn ask_permission() {
    unsafe {
        let keys = [kAXTrustedCheckOptionPrompt];
        let values = [kCFBooleanTrue];
        let d = CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), values.as_ptr(), 1, (&raw const kCFTypeDictionaryKeyCallBacks).cast(), (&raw const kCFTypeDictionaryValueCallBacks).cast());
        if !d.is_null() {
            AXIsProcessTrustedWithOptions(d);
            CFRelease(d);
        }
    }
    let _ = std::process::Command::new("open").arg(URL_AX).spawn();
}

/// RiotKVM es la app activa (`[[NSRunningApplication currentApplication] isActive]`, seguro desde cualquier hilo).
fn ours() -> bool {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let send_obj: unsafe extern "C" fn(Ref, Ref) -> Ref = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let send_bool: unsafe extern "C" fn(Ref, Ref) -> i8 = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let cls = objc_getClass(c"NSRunningApplication".as_ptr());
        let app = if cls.is_null() { std::ptr::null_mut() } else { send_obj(cls, sel_registerName(c"currentApplication".as_ptr())) };
        let active = !app.is_null() && send_bool(app, sel_registerName(c"isActive".as_ptr())) != 0;
        objc_autoreleasePoolPop(pool);
        active
    }
}

/// Teclado ISO (el de la tecla `<` junto al Mayús izquierdo), según el tipo que trae cada evento.
fn is_iso(kbd_type: i64) -> bool {
    let t = (kbd_type & 0xFF) as u16;
    let c = KBD.load(Relaxed);
    if c & 0x8000 != 0 && c & 0xFF == t {
        return c & 0x100 != 0;
    }
    let iso = unsafe { KBGetLayoutType(t as i16) } == u32::from_be_bytes(*b"ISO ");
    KBD.store(0x8000 | if iso { 0x100 } else { 0 } | t, Relaxed);
    iso
}

/// keycode de macOS (kVK_*) -> uso HID. En teclados ISO, macOS intercambia las dos teclas de junto al 1 y al Mayús
/// izquierdo: kVK_ISO_Section (0x0A) es la de arriba a la izquierda (`º`, `§`) y kVK_ANSI_Grave (0x32) la de `<`.
pub fn hid_from_mac(kc: u16, iso: bool) -> Option<u8> {
    Some(match kc {
        0x0A if iso => 0x35,
        0x32 if iso => 0x64,
        0x0A => 0x64,
        0x32 => 0x35,
        0x00 => 0x04, // A
        0x0B => 0x05, // B
        0x08 => 0x06, // C
        0x02 => 0x07, // D
        0x0E => 0x08, // E
        0x03 => 0x09, // F
        0x05 => 0x0A, // G
        0x04 => 0x0B, // H
        0x22 => 0x0C, // I
        0x26 => 0x0D, // J
        0x28 => 0x0E, // K
        0x25 => 0x0F, // L
        0x2E => 0x10, // M
        0x2D => 0x11, // N
        0x1F => 0x12, // O
        0x23 => 0x13, // P
        0x0C => 0x14, // Q
        0x0F => 0x15, // R
        0x01 => 0x16, // S
        0x11 => 0x17, // T
        0x20 => 0x18, // U
        0x09 => 0x19, // V
        0x0D => 0x1A, // W
        0x07 => 0x1B, // X
        0x10 => 0x1C, // Y
        0x06 => 0x1D, // Z
        0x12 => 0x1E, // 1
        0x13 => 0x1F, // 2
        0x14 => 0x20, // 3
        0x15 => 0x21, // 4
        0x17 => 0x22, // 5
        0x16 => 0x23, // 6
        0x1A => 0x24, // 7
        0x1C => 0x25, // 8
        0x19 => 0x26, // 9
        0x1D => 0x27, // 0
        0x24 => 0x28, // Intro
        0x35 => 0x29, // Esc
        0x33 => 0x2A, // Retroceso
        0x30 => 0x2B, // Tab
        0x31 => 0x2C, // Espacio
        0x1B => 0x2D, // -
        0x18 => 0x2E, // =
        0x21 => 0x2F, // [
        0x1E => 0x30, // ]
        0x2A => 0x31, // \
        0x29 => 0x33, // ;
        0x27 => 0x34, // '
        0x2B => 0x36, // ,
        0x2F => 0x37, // .
        0x2C => 0x38, // /
        0x39 => 0x39, // Bloq Mayús
        0x7A => 0x3A, // F1
        0x78 => 0x3B, // F2
        0x63 => 0x3C, // F3
        0x76 => 0x3D, // F4
        0x60 => 0x3E, // F5
        0x61 => 0x3F, // F6
        0x62 => 0x40, // F7
        0x64 => 0x41, // F8
        0x65 => 0x42, // F9
        0x6D => 0x43, // F10
        0x67 => 0x44, // F11
        0x6F => 0x45, // F12
        0x72 => 0x49, // Help = Insert de un teclado de PC
        0x73 => 0x4A, // Inicio
        0x74 => 0x4B, // RePág
        0x75 => 0x4C, // Supr
        0x77 => 0x4D, // Fin
        0x79 => 0x4E, // AvPág
        0x7C => 0x4F, // →
        0x7B => 0x50, // ←
        0x7D => 0x51, // ↓
        0x7E => 0x52, // ↑
        0x47 => 0x53, // Clear del numérico = Bloq Num
        0x4B => 0x54, // KP /
        0x43 => 0x55, // KP *
        0x4E => 0x56, // KP -
        0x45 => 0x57, // KP +
        0x4C => 0x58, // KP Intro
        0x53 => 0x59, // KP 1
        0x54 => 0x5A, // KP 2
        0x55 => 0x5B, // KP 3
        0x56 => 0x5C, // KP 4
        0x57 => 0x5D, // KP 5
        0x58 => 0x5E, // KP 6
        0x59 => 0x5F, // KP 7
        0x5B => 0x60, // KP 8
        0x5C => 0x61, // KP 9
        0x52 => 0x62, // KP 0
        0x41 => 0x63, // KP .
        0x6E => 0x65, // Menú contextual (teclado de PC)
        0x51 => 0x67, // KP =
        0x69 => 0x68, // F13 (Impr Pant en teclados de PC)
        0x6B => 0x69, // F14
        0x71 => 0x6A, // F15
        0x6A => 0x6B, // F16
        0x40 => 0x6C, // F17
        0x4F => 0x6D, // F18
        0x50 => 0x6E, // F19
        0x5A => 0x6F, // F20
        0x4A => 0x7F, // Silencio
        0x48 => 0x80, // Volumen +
        0x49 => 0x81, // Volumen -
        0x5F => 0x85, // JIS KP ,
        0x5E => 0x87, // JIS _ (Ro)
        0x5D => 0x89, // JIS ¥
        0x68 => 0x90, // JIS Kana
        0x66 => 0x91, // JIS Eisu
        0x3B => 0xE0, // Control izq
        0x38 => 0xE1, // Mayús izq
        0x3A => 0xE2, // Opción izq -> Alt
        0x37 => 0xE3, // Cmd izq -> GUI
        0x3E => 0xE4, // Control der
        0x3C => 0xE5, // Mayús der
        0x3D => 0xE6, // Opción der -> AltGr
        0x36 => 0xE7, // Cmd der -> GUI
        // fn (0x3F) y las teclas de Mission Control, Launchpad, Spotlight, dictado... no tienen uso HID: se tragan
        _ => return None,
    })
}

/// En flagsChanged: ¿la tecla modificadora `kc` queda pulsada? (por el bit de su lado; sin bits por lado, el genérico)
fn modifier_down(kc: u16, flags: u64) -> Option<bool> {
    let (side, generic) = match kc {
        0x3B => (0x01, F_CTRL),
        0x38 => (0x02, F_SHIFT),
        0x3C => (0x04, F_SHIFT),
        0x37 => (0x08, F_CMD),
        0x36 => (0x10, F_CMD),
        0x3A => (0x20, F_ALT),
        0x3D => (0x40, F_ALT),
        0x3E => (0x2000, F_CTRL),
        _ => return None,
    };
    Some(if flags & F_DEVICE != 0 { flags & side != 0 } else { flags & generic != 0 })
}

/// Modificadores locales (atajos): bit0 ctrl, bit1 shift, bit2 alt, bit3 cmd.
fn mods(flags: u64) -> u8 {
    (flags & F_CTRL != 0) as u8 | ((flags & F_SHIFT != 0) as u8) << 1 | ((flags & F_ALT != 0) as u8) << 2 | ((flags & F_CMD != 0) as u8) << 3
}

fn send(c: Cmd) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(c);
    }
}

fn repaint() {
    if let Some(r) = REPAINT.get() {
        r();
    }
}

fn key(u: u8, down: bool) {
    if super::claim(u, down) {
        riotkvm_core::latency::mark_event();
        send(Cmd::Key { usage: u, down });
        crate::dlog::bump(&crate::dlog::KEYS);
        crate::dlog!("tap -> Key usage={:#04x} down={}", u, down);
    }
}

/// Decide un evento de teclado: `true` = tragarlo (no llega al sistema). Sin FFI, para poder probarlo.
fn handle(kind: u32, kc: u16, flags: u64, iso: bool, ours: bool) -> bool {
    if !matches!(kind, KEY_DOWN | KEY_UP | FLAGS_CHANGED) {
        return false;
    }
    let m = mods(flags);
    if CAPTURED.load(Relaxed) && ours {
        if kind == KEY_UP && EATEN.load(Relaxed) == kc + 1 {
            EATEN.store(0, Relaxed); // soltar de V/Insert tras pegar: ya no queda nada que tragar fuera de la captura
        }
        if kind == KEY_DOWN {
            // atajo local de pegar el portapapeles (no llega al servidor)
            if let Some((k, want)) = PasteChord::from_code(PASTE_CHORD.load(Relaxed)).mac_key_mods() {
                if kc == k && m & 0xF == want {
                    PASTE.store(true, Relaxed);
                    EATEN.store(kc + 1, Relaxed);
                    send(Cmd::ReleaseAll); // los modificadores ya pulsados no deben quedar en el servidor
                    repaint();
                    return true;
                }
            }
        }
        let escape = kind == KEY_DOWN && kc == KC_F12 && m & 3 == 3;
        if BLOCKED.load(Relaxed) && !escape {
            if kind == KEY_DOWN && kc == KC_ESC {
                CANCEL.store(true, Relaxed);
                repaint();
            }
            return true; // pegado en curso: nada se reenvía
        }
        if escape {
            CAPTURED.store(false, Relaxed);
            CHORD.store(true, Relaxed);
            EATEN.store(KC_F12 + 1, Relaxed);
            send(Cmd::ReleaseAll);
            repaint();
            return true;
        }
        match kind {
            // Bloq Mayús: macOS solo avisa al cambiar de estado (sin soltar): se manda una pulsación entera
            FLAGS_CHANGED if kc == KC_CAPS => {
                key(0x39, true);
                key(0x39, false);
            }
            FLAGS_CHANGED => match (modifier_down(kc, flags), hid_from_mac(kc, iso)) {
                (Some(down), Some(u)) => key(u, down),
                _ => crate::dlog!("tap: flagsChanged kc={kc:#x} sin uso HID (tragado)"),
            },
            _ => match hid_from_mac(kc, iso) {
                Some(u) => key(u, kind == KEY_DOWN),
                None => crate::dlog!("tap: kc={kc:#x} sin uso HID (tecla tragada, no enviada)"),
            },
        }
        return true; // se traga TODA la tecla mientras dura la captura
    }
    if kind == KEY_UP && EATEN.load(Relaxed) == kc + 1 {
        EATEN.store(0, Relaxed);
        return true; // el soltar de la tecla del atajo (F12, V, Insert)
    }
    false
}

unsafe extern "C" fn tap_cb(_proxy: Ref, kind: u32, event: Ref, _info: Ref) -> Ref {
    if kind == TAP_DISABLED_BY_TIMEOUT || kind == TAP_DISABLED_BY_USER_INPUT {
        let p = PORT.load(Relaxed);
        if !p.is_null() {
            CGEventTapEnable(p, true); // macOS lo apaga si el callback tarda: se vuelve a encender
        }
        crate::dlog!("tap desactivado por el sistema ({kind:#x}): reactivado");
        return event;
    }
    crate::dlog::bump(&crate::dlog::HOOK_SEEN);
    let kc = CGEventGetIntegerValueField(event, FIELD_KEYCODE) as u16;
    let flags = CGEventGetFlags(event);
    let captured = CAPTURED.load(Relaxed);
    let ours = captured && ours();
    let iso = captured && is_iso(CGEventGetIntegerValueField(event, FIELD_KBD_TYPE));
    if DEBUG.load(Relaxed) {
        eprintln!("tap tipo={kind} kc={kc:#x} flags={flags:#x} captured={captured} ours={ours}");
    }
    if handle(kind, kc, flags, iso, ours) {
        std::ptr::null_mut()
    } else {
        event
    }
}

/// Crea el tap en un hilo propio con su CFRunLoop. `false` sin permiso de Accesibilidad o si macOS lo rechaza;
/// se puede volver a llamar (al conceder el permiso).
pub fn install(tx: Sender<Cmd>, repaint: impl Fn() + Send + Sync + 'static) -> bool {
    if INSTALLED.load(Relaxed) {
        return true;
    }
    if permission_missing() {
        return false;
    }
    let _ = TX.set(tx);
    let _ = REPAINT.set(Box::new(repaint));
    DEBUG.store(riotkvm_core::config::env_os("HOOK_DEBUG").is_some(), Relaxed);
    let (rtx, rrx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("riotkvm-tap".into()).spawn(move || unsafe {
        let mask = (1u64 << KEY_DOWN) | (1 << KEY_UP) | (1 << FLAGS_CHANGED);
        // entrada HID (lo antes posible); si no se deja, el de sesión
        let mut port = CGEventTapCreate(0, 0, 0, mask, tap_cb, std::ptr::null_mut());
        if port.is_null() {
            port = CGEventTapCreate(1, 0, 0, mask, tap_cb, std::ptr::null_mut());
        }
        if port.is_null() {
            eprintln!("riotkvm-gui: CGEventTapCreate falló (¿permiso de Accesibilidad?)");
            let _ = rtx.send(false);
            return;
        }
        PORT.store(port, Relaxed);
        let src = CFMachPortCreateRunLoopSource(std::ptr::null(), port, 0);
        CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
        CGEventTapEnable(port, true);
        let _ = rtx.send(true);
        CFRunLoopRun();
    });
    let ok = spawned.is_ok() && rrx.recv().unwrap_or(false);
    INSTALLED.store(ok, Relaxed);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn keycode_table() {
        assert_eq!(hid_from_mac(0x00, false), Some(0x04)); // A
        assert_eq!(hid_from_mac(0x06, false), Some(0x1D)); // Z
        assert_eq!(hid_from_mac(0x1D, false), Some(0x27)); // 0
        assert_eq!(hid_from_mac(0x30, false), Some(0x2B)); // Tab (Cmd+Tab)
        assert_eq!(hid_from_mac(0x31, false), Some(0x2C)); // Espacio (Cmd+Espacio)
        assert_eq!(hid_from_mac(0x7B, false), Some(0x50)); // ← (Ctrl+←)
        assert_eq!(hid_from_mac(0x7E, false), Some(0x52)); // ↑ (Mission Control)
        assert_eq!(hid_from_mac(0x7A, false), Some(0x3A)); // F1
        assert_eq!(hid_from_mac(0x6F, false), Some(0x45)); // F12
        assert_eq!(hid_from_mac(0x37, false), Some(0xE3)); // Cmd izq
        assert_eq!(hid_from_mac(0x36, false), Some(0xE7)); // Cmd der
        assert_eq!(hid_from_mac(0x3A, false), Some(0xE2)); // Opción izq
        assert_eq!(hid_from_mac(0x3D, false), Some(0xE6)); // Opción der
        assert_eq!(hid_from_mac(0x3E, false), Some(0xE4)); // Control der
        assert_eq!(hid_from_mac(0x3F, false), None); // fn
        // ISO: `º` arriba a la izquierda y `<` junto al Mayús
        assert_eq!(hid_from_mac(0x0A, true), Some(0x35));
        assert_eq!(hid_from_mac(0x32, true), Some(0x64));
        assert_eq!(hid_from_mac(0x32, false), Some(0x35));
        // ningún uso repetido (salvo el par ISO/ANSI)
        let mut seen = std::collections::HashMap::new();
        for kc in 0..=0x7Fu16 {
            if let Some(u) = hid_from_mac(kc, false) {
                assert!(seen.insert(u, kc).is_none(), "uso {u:#x} repetido (kc {kc:#x} y {:#x})", seen[&u]);
            }
        }
    }

    #[test]
    fn modifiers_by_side() {
        let lcmd = F_CMD | 0x08;
        assert_eq!(modifier_down(0x37, lcmd), Some(true));
        assert_eq!(modifier_down(0x36, lcmd), Some(false), "Cmd der sigue suelto");
        assert_eq!(modifier_down(0x37, 0x100), Some(false), "soltado");
        assert_eq!(modifier_down(0x3B, F_CTRL), Some(true), "sin bits por lado, el genérico");
        assert_eq!(modifier_down(0x3F, F_CMD), None);
        assert_eq!(mods(F_CTRL | F_SHIFT | F_CMD), 0b1011);
    }

    /// Toda letra, cifra, F1..F12, flecha y modificador tiene uso, y los usos HID salen en su rango estándar.
    #[test]
    fn keycode_table_covers_the_basics() {
        let used: std::collections::HashSet<u8> = (0..=0x7Fu16).filter_map(|kc| hid_from_mac(kc, false)).collect();
        for u in (0x04..=0x27).chain(0x28..=0x2C).chain(0x3A..=0x45).chain(0x4F..=0x52).chain(0xE0..=0xE7) {
            assert!(used.contains(&u), "falta el uso {u:#x}");
        }
        // ISO y ANSI dan los mismos usos (solo cambia qué tecla es cuál)
        let iso: std::collections::HashSet<u8> = (0..=0x7Fu16).filter_map(|kc| hid_from_mac(kc, true)).collect();
        assert_eq!(used, iso);
        assert_eq!(hid_from_mac(0x0A, false), Some(0x64));
        // fuera de la tabla de keycodes de macOS: nada
        assert_eq!(hid_from_mac(0x80, false), None);
        assert_eq!(hid_from_mac(0xFFFF, true), None);
    }

    /// Recorre `handle` con eventos sintéticos (sin tap real ni permiso): traga, manda como físicas, filtra el
    /// autorepetido, el atajo de escape libera, el pegado se queda en local y sin captura todo pasa.
    #[test]
    fn handle_swallows_forwards_and_releases_on_chord() {
        let (tx, rx) = channel();
        TX.set(tx).unwrap();
        // sin captura: pasa al sistema
        assert!(!handle(KEY_DOWN, 0x30, F_CMD, false, true));
        set_captured(true);
        // con captura pero otra app activa: pasa
        assert!(!handle(KEY_DOWN, 0x30, F_CMD, false, false));
        // Cmd+Tab: se traga y llegan GUI izq y Tab
        assert!(handle(FLAGS_CHANGED, 0x37, F_CMD | 0x08, false, true));
        assert!(matches!(rx.try_recv(), Ok(Cmd::Key { usage: 0xE3, down: true })));
        assert!(handle(KEY_DOWN, 0x30, F_CMD | 0x08, false, true));
        assert!(matches!(rx.try_recv(), Ok(Cmd::Key { usage: 0x2B, down: true })));
        assert!(handle(KEY_DOWN, 0x30, F_CMD | 0x08, false, true));
        assert!(rx.try_recv().is_err(), "autorepetido filtrado");
        assert!(handle(KEY_UP, 0x30, F_CMD | 0x08, false, true));
        assert!(matches!(rx.try_recv(), Ok(Cmd::Key { usage: 0x2B, down: false })));
        assert!(handle(FLAGS_CHANGED, 0x37, 0x100, false, true));
        assert!(matches!(rx.try_recv(), Ok(Cmd::Key { usage: 0xE3, down: false })));
        // Bloq Mayús: pulsación entera
        assert!(handle(FLAGS_CHANGED, KC_CAPS, 0x1_0000, false, true));
        assert!(matches!(rx.try_recv(), Ok(Cmd::Key { usage: 0x39, down: true })));
        assert!(matches!(rx.try_recv(), Ok(Cmd::Key { usage: 0x39, down: false })));
        // fn: se traga sin enviar
        assert!(handle(FLAGS_CHANGED, 0x3F, 0x80_0000, false, true));
        assert!(rx.try_recv().is_err());
        // pegar (Ctrl+Shift+V por defecto): local, suelta todo en el servidor y se traga el soltar de V
        set_paste_chord(PasteChord::CtrlShiftV);
        assert!(handle(KEY_DOWN, 0x09, F_CTRL | F_SHIFT, false, true));
        assert!(matches!(rx.try_recv(), Ok(Cmd::ReleaseAll)));
        assert!(take_paste());
        // pegado en curso: todo tragado y Esc cancela
        set_blocked(true);
        assert!(handle(KEY_DOWN, 0x00, 0, false, true));
        assert!(handle(KEY_DOWN, KC_ESC, 0, false, true));
        assert!(rx.try_recv().is_err());
        assert!(take_cancel());
        set_blocked(false);
        // Ctrl+Shift+F12: libera la captura
        assert!(handle(KEY_DOWN, KC_F12, F_CTRL | F_SHIFT, false, true));
        assert!(matches!(rx.try_recv(), Ok(Cmd::ReleaseAll)));
        assert!(take_chord_release());
        assert!(!CAPTURED.load(Relaxed));
        // el soltar de F12 se traga; lo siguiente pasa al sistema
        assert!(handle(KEY_UP, KC_F12, F_CTRL | F_SHIFT, false, true));
        assert!(!handle(KEY_DOWN, 0x00, 0, false, true));
        // con captura, F12 sola sí va al servidor
        set_captured(true);
        assert!(handle(KEY_DOWN, KC_F12, 0, false, true));
        assert!(matches!(rx.try_recv(), Ok(Cmd::Key { usage: 0x45, down: true })));
        set_captured(false);
    }
}
