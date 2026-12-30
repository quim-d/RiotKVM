//! Interfaz de transporte. Serie CDC hoy, BLE mañana, mock para pruebas.
//!
//! Contrato (síncrono desde el punto de vista del llamante, una línea de texto por orden):
//! - `send(line, wait=true)`  -> respuesta (`ok`, `host=1 ...`); `err ...` -> `Error::Device`.
//! - `send(line, wait=false)` -> encola y vuelve ya (no espera el `ok`). El primer `err` de los
//!   envíos sin espera se devuelve en el siguiente `flush()`.
//! - `flush()` espera las respuestas pendientes.
//!
//! Un transporte BLE implementará lo mismo; si el protocolo BLE es binario, la traducción
//! línea -> trama vive dentro de ese transporte, sin tocar `input`/CLI.

pub mod ble;
pub mod events;
pub mod io;
pub mod echo;
pub mod mock;
pub mod select;
pub mod serial;
pub mod trace;

use crate::error::Result;
use std::sync::Arc;
use std::time::Duration;

pub use io::{IoConfig, IoTransport, Link};
pub use echo::EchoTransport;
pub use mock::{MockHandle, MockTransport};
pub use serial::{find_dongle_in, list_ports, PortInfo, SerialTransport, PID, VID};
pub use events::{LinkState, SecInfo, TEvent};
pub use trace::Trace;

/// Hasta dónde se sabe que ha llegado lo enviado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirm {
    /// El PC ha recogido por USB todos los informes (firmware 1.4.0+).
    Host,
    /// El dongle lo ha recibido y ejecutado; no puede asegurar que el PC lo recogiera.
    Dongle,
}

impl Confirm {
    pub fn name(self) -> &'static str {
        match self {
            Confirm::Host => "pc",
            Confirm::Dongle => "dongle",
        }
    }
    pub fn parse(s: &str) -> Confirm {
        if s == "pc" {
            Confirm::Host
        } else {
            Confirm::Dongle
        }
    }
}

/// Aviso de que el transporte tiene eventos o un error que recoger (ver [`Transport::set_waker`]).
pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub trait Transport: Send {
    fn name(&self) -> &str;
    fn send(&mut self, line: &str, wait: bool) -> Result<Option<String>>;
    fn flush(&mut self) -> Result<()>;
    /// Barrera: espera a que lo enviado haya llegado (al PC si el firmware sabe decirlo) y devuelve el primer error que
    /// haya notificado el dongle. `flush` solo garantiza que ha salido de aquí: un `err busy` podía llegar después.
    fn confirm(&mut self) -> Result<Confirm> {
        self.flush()?; // serie: cada orden ya espera su `ok`
        Ok(Confirm::Dongle)
    }
    /// Descripción legible de la acción en curso para el historial de quien comparte el enlace. NUNCA lleva el texto tecleado.
    fn annotate(&mut self, _what: &str) {}
    /// Error diferido (p. ej. un ERR del dongle) sin esperar a que salga nada: para el hilo de entrada interactivo.
    fn poll_error(&mut self) -> Result<()> {
        Ok(())
    }
    fn close(&mut self) -> Result<()>;
    /// Instrumentación de latencia (timestamps por orden), si el transporte la ofrece.
    fn trace(&self) -> Option<Arc<Trace>> {
        None
    }
    /// Eventos asíncronos del transporte (estado del enlace, estado del dongle empujado por EVT...).
    fn poll_events(&mut self) -> Vec<TEvent> {
        Vec::new()
    }
    /// Pide que se llame a `w` cada vez que haya algo nuevo en `poll_events` o en `poll_error`, para que quien los
    /// recoge duerma en vez de sondear. `false` = el transporte no avisa (hay que sondear).
    fn set_waker(&mut self, _w: Waker) -> bool {
        false
    }
    /// `true` si el transporte se reconecta solo (BLE): un fallo de enlace NO exige abrir otro transporte.
    fn self_healing(&self) -> bool {
        false
    }
    /// Estado actual del enlace (`None` si el transporte no distingue estados: serie/mock).
    fn link_state(&self) -> Option<LinkState> {
        None
    }
    /// Seguridad del enlace BLE (cifrado o en claro). `None` = no aplica (serie, mock) o aún sin enlace.
    fn security(&self) -> Option<SecInfo> {
        None
    }
    /// RTT de un ping con secuencia (BLE) o, por defecto, de un `status`.
    fn ping(&mut self) -> Result<Duration> {
        let t = std::time::Instant::now();
        self.send(&crate::protocol::status(), true)?;
        Ok(t.elapsed())
    }
    /// Lanza un ping SIN esperar el pong (sesión interactiva: no frena la entrada un RTT cada segundo). El RTT llega
    /// como `TEvent::Rtt` en `poll_events`. Por defecto (serie/mock) equivale a `ping`.
    fn ping_nowait(&mut self) -> Result<()> {
        self.ping().map(|_| ())
    }
}
