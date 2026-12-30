//! Opciones de la sesión y sistema del equipo controlado (camino de los clics del ratón absoluto).

/// Opciones de la sesión.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionOpts {
    /// En modo ABSOLUTO, botones y rueda salen por el ratón RELATIVO (`mbr`, rueda `mm`) justo tras el `ma` de la posición.
    /// Defecto true (workaround: el Fedora no reacciona a los botones del informe absoluto). `RIOTKVM_ABS_BUTTONS=abs` lo desactiva.
    /// Se cambia en caliente con `Cmd::SetOpts` (la GUI lo elige según el sistema del equipo controlado, ver `TargetOs`).
    pub abs_buttons_via_rel: bool,
}

impl Default for SessionOpts {
    fn default() -> Self {
        SessionOpts { abs_buttons_via_rel: abs_buttons_env_override().unwrap_or(true) }
    }
}

/// `RIOTKVM_ABS_BUTTONS`: `abs` -> botones por el informe absoluto (false); cualquier otro valor -> por el relativo (true).
pub fn parse_abs_buttons(v: &str) -> bool {
    v.trim() != "abs"
}

/// Override del entorno (`RIOTKVM_ABS_BUTTONS`), si está definido: manda sobre lo guardado al arrancar.
pub fn abs_buttons_env_override() -> Option<bool> {
    crate::config::env("ABS_BUTTONS").map(|v| parse_abs_buttons(&v))
}

/// Sistema del equipo controlado: preajuste de compatibilidad para los clics y la rueda del ratón ABSOLUTO.
/// Comprobado con hardware: Fedora (sesión Wayland) no reacciona a los botones del informe absoluto (necesita el
/// relativo); el macOS destino solo hace caso a los botones del informe absoluto; Windows funciona por el relativo (el
/// defecto). Linux se separa por sesión gráfica, no por distribución (Debian y Arch no cambian nada): X11 va por el
/// relativo como Wayland hasta que se compruebe con hardware si acepta los del absoluto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOs {
    Windows,
    Macos,
    LinuxX11,
    LinuxWayland,
}

impl TargetOs {
    pub const ALL: [TargetOs; 4] = [TargetOs::Windows, TargetOs::Macos, TargetOs::LinuxX11, TargetOs::LinuxWayland];

    /// Nombre estable (persistencia).
    pub fn name(self) -> &'static str {
        match self {
            TargetOs::Windows => "windows",
            TargetOs::Macos => "macos",
            TargetOs::LinuxX11 => "x11",
            TargetOs::LinuxWayland => "wayland",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TargetOs::Windows => "Windows",
            TargetOs::Macos => "macOS",
            TargetOs::LinuxX11 => "Linux X11",
            TargetOs::LinuxWayland => "Linux Wayland",
        }
    }

    pub fn parse(s: &str) -> Option<TargetOs> {
        match s.trim().to_ascii_lowercase().as_str() {
            "windows" | "win" => Some(TargetOs::Windows),
            "macos" | "mac" | "osx" => Some(TargetOs::Macos),
            "x11" | "linux-x11" | "xorg" => Some(TargetOs::LinuxX11),
            // los nombres viejos: «fedora» se comprobó en Wayland, y «linux» hacía exactamente lo mismo
            "wayland" | "linux-wayland" | "linux" | "fedora" => Some(TargetOs::LinuxWayland),
            _ => None,
        }
    }

    /// true = clics y rueda por el ratón relativo (workaround); false = por el informe absoluto.
    pub fn abs_buttons_via_rel(self) -> bool {
        !matches!(self, TargetOs::Macos)
    }

    pub fn opts(self) -> SessionOpts {
        SessionOpts { abs_buttons_via_rel: self.abs_buttons_via_rel() }
    }
}

/// Sistema del servidor guardado por la GUI (`target.txt`: `os=...`, `clicks=abs|rel`) y si los clics absolutos salen por el
/// ratón relativo. `RIOTKVM_ABS_BUTTONS` manda. `None` = elegido a mano.
pub fn saved_target() -> (Option<TargetOs>, bool) {
    if let Some(v) = abs_buttons_env_override() {
        return (None, v);
    }
    let mut os = Some(TargetOs::Windows);
    let mut via_rel = true;
    let mut manual = false;
    for l in crate::config::load("target.txt").unwrap_or_default().lines() {
        match l.split_once('=') {
            Some(("os", v)) if v.trim() == "manual" => manual = true,
            Some(("os", v)) => os = TargetOs::parse(v).or(os),
            Some(("clicks", v)) => via_rel = v.trim() != "abs",
            _ => {}
        }
    }
    if manual {
        (None, via_rel)
    } else {
        (os, os.map(|o| o.abs_buttons_via_rel()).unwrap_or(true))
    }
}

