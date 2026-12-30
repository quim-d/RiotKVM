//! Preferencias de la ventana guardadas en el directorio de estado: modo de ratón, pegado y resolución del vídeo.

/// Modo de ratón elegido por la persona. `Auto`: absoluto, y relativo mientras el dongle avise de BIOS (`boot`), que es
/// justo cuando el absoluto no funciona. Se guarda en `mouse.txt`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MousePref {
    Auto,
    Abs,
    Rel,
}

impl MousePref {
    pub(super) fn load() -> MousePref {
        match riotkvm_core::config::load("mouse.txt").as_deref().map(str::trim) {
            Some("abs") => MousePref::Abs,
            Some("rel") => MousePref::Rel,
            _ => MousePref::Auto,
        }
    }
    pub(super) fn save(self) {
        riotkvm_core::config::save("mouse.txt", match self {
            MousePref::Auto => "auto",
            MousePref::Abs => "abs",
            MousePref::Rel => "rel",
        });
    }
}

/// Modos ofrecidos en el desplegable (MJPEG: el único formato que da 30-60 fps en esta capturadora). Etiqueta = clave de `i18n`.
pub const VIDEO_MODES: &[(&str, u32, u32, u32)] = &[("vid.m1080", 1920, 1080, 30), ("vid.m720_60", 1280, 720, 60), ("vid.m720_30", 1280, 720, 30)];

fn mode_path() -> Option<std::path::PathBuf> {
    Some(riotkvm_core::config::state_dir()?.join("video_mode.txt"))
}

/// Última resolución elegida en el desplegable ("WxH@fps").
pub fn load_video_mode() -> Option<(u32, u32, u32)> {
    let s = std::fs::read_to_string(mode_path()?).ok()?;
    let (r, f) = s.trim().split_once('@')?;
    let (w, h) = r.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?, f.parse().ok()?))
}

pub(super) fn save_video_mode(w: u32, h: u32, fps: u32) {
    if let Some(p) = mode_path() {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, format!("{w}x{h}@{fps}"));
    }
}

/// Textos de más de esto piden confirmación antes de teclearse (configurable: "confirmar siempre").
pub(super) const CONFIRM_OVER: usize = 500;

/// Ajustes del pegado, persistidos en `%APPDATA%\riotkvm\paste.txt`.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct PasteCfg {
    /// "teclas físicas": posición US, sin depender del layout del servidor (BIOS).
    pub(super) physical: bool,
    pub(super) per_key_ms: u32,
    pub(super) confirm_always: bool,
}

impl PasteCfg {
    pub(super) fn load() -> PasteCfg {
        let mut c = PasteCfg { physical: false, per_key_ms: 5, confirm_always: false };
        if let Some(t) = riotkvm_core::config::load("paste.txt") {
            for l in t.lines() {
                match l.split_once('=') {
                    Some(("physical", v)) => c.physical = v.trim() == "1",
                    Some(("ms", v)) => c.per_key_ms = v.trim().parse().unwrap_or(5).min(200),
                    Some(("confirm", v)) => c.confirm_always = v.trim() == "1",
                    _ => {}
                }
            }
        }
        c
    }
    pub(super) fn save(&self) {
        riotkvm_core::config::save("paste.txt", &format!("physical={}\nms={}\nconfirm={}\n", self.physical as u8, self.per_key_ms, self.confirm_always as u8));
    }
}

