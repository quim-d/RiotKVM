//! Enlace compartido: un solo proceso (la GUI abierta o un servicio en segundo plano) es dueño del dongle y de la
//! capturadora, y la CLI, el MCP y cualquier agente se conectan a él por un socket LOCAL del usuario.
//!
//! - Las órdenes no reconectan por BLE cada vez.
//! - La persona ve lo que hace el agente y puede quitarle el control ([`Control`]).
//!
//! Protocolo: una línea JSON por petición y por respuesta (tras una captura van sus bytes). Los `send` sin `wait` no se
//! contestan: su error sale en el siguiente `flush`/`confirm`.

mod client;
mod control;
mod daemon;
mod net;
mod server;

pub use client::{connect, connect_or_spawn, direct, open_shared, running, HubInfo, HubTransport, Who};
pub use control::{Control, Hist, Holder, Why};
pub use daemon::{run_daemon, DaemonOpts};
pub use server::{serve, Host, Server, SessionHost};

use crate::error::{Error, Result};
use serde_json::{json, Value};

/// Versión del protocolo del socket.
pub const VERSION: u64 = 1;

/// Qué captura se pide.
#[derive(Debug, Clone, PartialEq)]
pub struct ShotOpts {
    pub max_width: u32,
    pub png: bool,
    pub quality: u8,
    /// Espera antes de coger el cuadro (deja que la pantalla reaccione a lo último enviado).
    pub settle_ms: u64,
}

impl Default for ShotOpts {
    fn default() -> Self {
        ShotOpts { max_width: 1280, png: false, quality: 75, settle_ms: 0 }
    }
}

/// Captura codificada.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shot {
    pub mime: String,
    pub data: Vec<u8>,
    /// Tamaño de la imagen y del cuadro original.
    pub size: (u32, u32),
    pub source: (u32, u32),
    pub seq: u64,
    /// Antigüedad del cuadro al entregarlo.
    pub age_ms: u64,
    pub desc: String,
    /// El cuadro está entero en negro (llega señal, pero no hay imagen: BIOS, pantalla apagada o en reposo).
    pub black: bool,
}

/// Aviso para los agentes cuando la captura sale entera en negro (#6).
pub const BLACK_NOTE: &str = "la imagen llega entera en negro: hay señal, pero no se ve nada. Puede ser la BIOS (algunas no se ven por la capturadora: Intel NUC6CAYH con MS2109; para cambiarla hace falta un monitor normal), una pantalla apagada o en reposo (pulsa shift o mueve el ratón). No significa que el equipo esté colgado: comprueba el estado con `riotkvm status` o riotkvm.status(): proto=boot es la BIOS";

/// Espera sobre la pantalla.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaitOpts {
    /// true: hasta que cambie; false: hasta que lleve `quiet` sin cambiar.
    pub change: bool,
    pub timeout: f64,
    pub quiet: f64,
}

/// Quién da las imágenes (la GUI, o el servicio con su propia capturadora).
pub trait Screen: Send + Sync {
    fn shot(&self, o: &ShotOpts) -> Result<Shot>;
    /// true = ocurrió; false = venció el plazo. `cancel` se consulta a menudo.
    fn wait(&self, o: &WaitOpts, cancel: &dyn Fn() -> bool) -> Result<bool>;
}

pub(crate) fn err_json(e: &Error) -> Value {
    let kind = match e {
        Error::Usage(_) => "usage",
        Error::DeviceNotFound(_) => "notfound",
        Error::Device(_) => "device",
        Error::Transport(_) => "transport",
        Error::Paused(_) => "paused",
    };
    json!({ "ok": false, "kind": kind, "error": e.message() })
}

pub(crate) fn json_err(v: &Value) -> Error {
    let m = v["error"].as_str().unwrap_or("error sin detalle").to_string();
    match v["kind"].as_str() {
        Some("usage") => Error::Usage(m),
        Some("notfound") => Error::DeviceNotFound(m),
        Some("device") => Error::Device(m),
        Some("paused") => Error::Paused(m),
        _ => Error::Transport(m),
    }
}

#[cfg(test)]
mod tests;
