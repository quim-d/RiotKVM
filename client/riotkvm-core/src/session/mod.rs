//! Sesión interactiva (GUI, TUI...): un hilo dueño del `Kvm` que consume órdenes de entrada.
//!
//! Ruta de entrada:  hilo de UI / hook de teclado --`Cmd`--> hilo de sesión --> `Kvm` --> hilo de E/S.
//! - Quien genera la entrada solo hace un `mpsc::send` (no bloquea, no formatea, no toca el puerto).
//! - El hilo de sesión drena todo lo pendiente de una vez: el movimiento de ratón se agrupa en una
//!   sola orden por lote (`MouseCoalescer`), conservando el orden respecto a teclas y botones.
//! - Sondea `status` cada segundo (LEDs, host, RTT) y se reconecta solo si el dongle se va.

mod agent;
mod jobs;
mod run;
mod target;

pub use target::*;

use crate::error::{Error, Result};
use crate::hub::Control;
use crate::transport::{Confirm, LinkState, Transport};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum Cmd {
    Key { usage: u8, down: bool },
    MouseAbs { x: i64, y: i64 },
    MouseRel { dx: i64, dy: i64 },
    /// Rueda: positivo = arriba.
    Wheel { amount: i64, rel: bool },
    /// `name`: left | right | middle.
    Button { name: &'static str, down: bool, rel: bool },
    /// Combinación completa (`ctrl+alt+del`): pulsa y suelta. Equivale a `Keys`.
    Combo(String),
    /// Una o varias combinaciones separadas por espacios (`alt+f4 enter`, misma sintaxis que `riotkvm key`): se pulsan
    /// una tras otra y SIEMPRE se suelta todo al terminar o fallar.
    Keys(String),
    /// Repite una combinación cada `interval_ms` durante `secs` (p. ej. Supr/F2 para entrar en la BIOS). Se para con `cancel_job`.
    Repeat { combo: String, interval_ms: u32, secs: f32 },
    /// Cambia la distribución del teclado del servidor (nombre o alias).
    SetLayout(String),
    /// Teclea un texto largo por lotes (portapapeles). Cancelable con `cancel_job`.
    Paste(PasteJob),
    /// Escribe texto con el layout del destino.
    Type(String),
    /// Cambia las opciones de la sesión en caliente (camino de los clics del ratón absoluto). Se aplica en su sitio de la
    /// cola: lo anterior sale con las opciones viejas y lo posterior con las nuevas; si hay botones mantenidos se sueltan.
    SetOpts(SessionOpts),
    /// Luz del dongle (firmware 1.2.0+; persistente en el dongle). Se aplica en su sitio de la cola y se reenvía si el
    /// enlace se reconecta (lo último elegido en esta sesión). Respuesta: `Event::Led`.
    SetLed(crate::Led),
    /// Renombra el dongle (firmware 1.3.0+; persistente). Respuesta: `Event::Name`; firmware viejo: `Event::Name(None)`
    /// y `DeviceError` con [`crate::name::UNSUPPORTED`]. Sin enlace se descarta (la GUI solo lo ofrece conectada).
    SetName(String),
    /// Modo USB del dongle: `'A'` solo microSD, `'B'` solo teclado y ratón, `'C'` las dos cosas. El dongle lo guarda y se
    /// reinicia (el servidor lo vuelve a enumerar y el enlace se reconecta solo). Antes se suelta todo.
    SetMode(char),
    ReleaseAll,
    /// Lee los propietarios del dongle conectado (BLE proto 2). Respuesta: `Event::Owners`.
    Owners,
    /// Quita un propietario del dongle (`0xFF` = a este equipo: «Liberar este dongle»). Después se vuelve a leer la lista.
    ForgetOwner(u8),
    /// Comparte la sesión con agentes: a partir de aquí la entrada de la persona les quita el control.
    Share(Arc<Control>),
    /// Orden de un agente conectado por el socket local.
    Agent(AgentCmd),
    /// Interna: el transporte tiene eventos o un error que recoger (ver `Transport::set_waker`). No hace nada más.
    #[doc(hidden)]
    Wake,
    Quit,
}

/// Orden de un agente. Si `epoch` ya no es la vigente (la persona ha tomado el control) se descarta.
#[derive(Debug, Clone)]
pub struct AgentCmd {
    pub epoch: (Arc<AtomicU64>, u64),
    pub op: AgentOp,
}

#[derive(Debug, Clone)]
pub enum AgentOp {
    /// Sin espera: el error sale en el siguiente `Flush`/`Confirm`.
    Send(String),
    Ask(String, Sender<Result<String>>),
    Flush(Sender<Result<()>>),
    Confirm(Sender<Result<Confirm>>),
    Ping(Sender<Result<Duration>>),
    /// El agente se ha ido con algo pulsado.
    Release,
}

impl AgentOp {
    /// Contesta con un error (`Send` y `Release` no tienen a quién).
    fn refuse(self, e: Error) {
        match self {
            AgentOp::Ask(_, r) => drop(r.send(Err(e))),
            AgentOp::Flush(r) => drop(r.send(Err(e))),
            AgentOp::Confirm(r) => drop(r.send(Err(e))),
            AgentOp::Ping(r) => drop(r.send(Err(e))),
            AgentOp::Send(_) | AgentOp::Release => {}
        }
    }
}

impl Cmd {
    /// ¿Es entrada de la persona? (soltar teclas no cuenta: la ventana lo hace sola al perder el foco)
    fn is_human(&self) -> bool {
        match self {
            Cmd::Key { down, .. } | Cmd::Button { down, .. } => *down,
            Cmd::MouseAbs { .. } | Cmd::MouseRel { .. } | Cmd::Wheel { .. } | Cmd::Combo(_) | Cmd::Keys(_) | Cmd::Repeat { .. } | Cmd::Paste(_) | Cmd::Type(_) => true,
            _ => false,
        }
    }
}

/// Trabajo de tecleo de texto. El contenido NUNCA se muestra en `Debug` ni en logs (puede llevar contraseñas).
#[derive(Clone)]
pub struct PasteJob {
    pub text: String,
    /// Distribución a usar (`us` = "teclas físicas" para BIOS).
    pub layout: String,
    /// Pausa por pulsación en ms (0 = lo más rápido que admita el enlace). Defecto recomendado: 5.
    pub per_key_ms: u32,
}

impl std::fmt::Debug for PasteJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PasteJob {{ chars: {}, layout: {}, per_key_ms: {} }}", self.text.chars().count(), self.layout, self.per_key_ms)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Progreso de un trabajo largo (pegado, repetición): hechos / total (0 = desconocido).
    Job { label: String, done: usize, total: usize },
    /// Fin de un trabajo (o de un envío de teclas): resumen para la barra de estado.
    JobDone { label: String, summary: String, error: Option<String>, cancelled: bool },
    /// Estado del enlace (buscando / conectando / conectado / reconectando). Serie: Connected o Reconnecting.
    Link(LinkState),
    /// Estado del dongle: host USB, HID, LEDs, SD, modo (A/B/C, BLE), boot protocol (BIOS).
    Status { host: bool, hidready: bool, leds: u8, sd: bool, mode: Option<String>, boot: bool },
    /// RTT del enlace en microsegundos (serie: `status`; BLE: ping con secuencia).
    Rtt(u64),
    /// El dongle rechazó una orden (`err nohost`...), con pista legible.
    DeviceError(String),
    /// Luz del dongle: el ajuste vigente (leído de `info` al conectar, o el recién aplicado). `None` = el firmware no
    /// admite control de la luz (anterior a 1.2.0).
    Led(Option<crate::Led>),
    /// Nombre del dongle (leído de `info` al conectar, o el recién puesto). `None` = el firmware no admite renombrar.
    Name(Option<String>),
    /// Versión del firmware (campo `fw=` de `info`, al conectar). `None` = firmware anterior al versionado.
    Firmware(Option<crate::FwVersion>),
    /// Seguridad del enlace (BLE): cifrado o en claro (firmware antiguo), qué dongle, si se ha desplazado a otro.
    Security(crate::transport::SecInfo),
    /// Resultado de emparejar: `Ok(dongle_id)` o el motivo.
    Paired(std::result::Result<String, String>),
    /// Propietarios del dongle conectado (o por qué no se pudieron leer).
    Owners(std::result::Result<Vec<crate::sec::Owner>, String>),
}

pub type Connector = Box<dyn FnMut() -> Result<Box<dyn Transport>> + Send>;

pub struct Session {
    pub tx: Sender<Cmd>,
    pub events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Session {
    /// `notify` se llama tras publicar cada evento (p. ej. `ctx.request_repaint()`).
    pub fn spawn(connect: Connector, layout: &str, notify: Option<Box<dyn Fn() + Send>>) -> Result<Session> {
        Session::spawn_with(connect, layout, notify, SessionOpts::default())
    }

    /// Para el trabajo largo en curso (pegado o repetición): suelta todas las teclas y botones.
    pub fn cancel_job(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn spawn_with(mut connect: Connector, layout: &str, notify: Option<Box<dyn Fn() + Send>>, opts: SessionOpts) -> Result<Session> {
        crate::layouts::get_layout(layout)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel2 = cancel.clone(); // falla pronto si el layout no existe
        let layout = layout.to_string();
        let (tx, rx) = channel::<Cmd>();
        let (etx, events) = channel::<Event>();
        let wake_tx = tx.clone();
        let join = std::thread::Builder::new()
            .name("riotkvm-session".into())
            .spawn(move || {
                crate::rt::boost_current_thread();
                let emit = |e: Event| {
                    let _ = etx.send(e);
                    if let Some(n) = &notify {
                        n();
                    }
                };
                run::Runner::new(&mut connect, &layout, wake_tx, &emit, &cancel2, opts).run(rx);
            })
            .map_err(|e| Error::Transport(e.to_string()))?;
        Ok(Session { tx, events, cancel, join: Some(join) })
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn is_link_error(e: &Error) -> bool {
    matches!(e, Error::Transport(_) | Error::DeviceNotFound(_))
}

#[cfg(test)]
mod tests;
