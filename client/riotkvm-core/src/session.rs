//! Sesión interactiva (GUI, TUI...): un hilo dueño del `Kvm` que consume órdenes de entrada.
//!
//! Ruta de entrada:  hilo de UI / hook de teclado --`Cmd`--> hilo de sesión --> `Kvm` --> hilo de E/S.
//! - Quien genera la entrada solo hace un `mpsc::send` (no bloquea, no formatea, no toca el puerto).
//! - El hilo de sesión drena todo lo pendiente de una vez: el movimiento de ratón se agrupa en una
//!   sola orden por lote (`MouseCoalescer`), conservando el orden respecto a teclas y botones.
//! - Sondea `status` cada segundo (LEDs, host, RTT) y se reconecta solo si el dongle se va.

use crate::error::{Error, Result};
use crate::input::{Kvm, MouseCoalescer};
use crate::hub::Control;
use crate::transport::{Confirm, LinkState, TEvent, Transport};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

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
                run(&mut connect, &layout, rx, wake_tx, &emit, &cancel2, opts);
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

fn apply(k: &mut Kvm, co: &mut MouseCoalescer, c: Cmd, opts: SessionOpts) -> Result<()> {
    match c {
        Cmd::MouseAbs { x, y } => {
            co.set_abs(x, y);
            return Ok(());
        }
        Cmd::MouseRel { dx, dy } => {
            co.add_rel(dx, dy);
            return Ok(());
        }
        _ => {}
    }
    // cualquier otra orden respeta el orden: antes se vacía el movimiento acumulado
    co.flush_into(k)?;
    match c {
        Cmd::Key { usage, down } => {
            if down {
                k.key_down(usage as i64)
            } else {
                k.key_up(usage as i64)
            }
        }
        Cmd::Wheel { amount, rel } => k.scroll(amount, rel || opts.abs_buttons_via_rel),
        Cmd::Button { name, down, rel } => {
            let rel = rel || opts.abs_buttons_via_rel; // modo absoluto: el botón sale por el ratón relativo (`mbr`)
            if down {
                k.button_down(name, rel)
            } else {
                k.button_up(name, rel)
            }
        }
        Cmd::Combo(s) | Cmd::Keys(s) => k.press(&s, 0.05),
        Cmd::SetLayout(n) => k.set_layout(&n),
        Cmd::Repeat { .. } | Cmd::Paste(_) => Ok(()), // los trata `run` (necesitan eventos y cancelación)
        Cmd::Type(s) => k.type_text(&s, 0.0),
        Cmd::ReleaseAll => k.release_all(),
        Cmd::Share(_) | Cmd::Agent(_) | Cmd::SetOpts(_) | Cmd::SetLed(_) | Cmd::SetName(_) | Cmd::SetMode(_) | Cmd::Owners | Cmd::ForgetOwner(_) | Cmd::Wake | Cmd::Quit | Cmd::MouseAbs { .. } | Cmd::MouseRel { .. } => Ok(()), // los trata `run`
    }
}

/// Cambio de opciones en caliente. El movimiento pendiente ya se vació (lo hace quien llama). Si cambia el camino de los
/// clics con botones mantenidos, se sueltan por los DOS informes: el destino podría haberlos recibido por cualquiera.
fn switch_opts(k: &mut Kvm, opts: &mut SessionOpts, new: SessionOpts) -> Result<()> {
    let held = k.buttons;
    if new.abs_buttons_via_rel != opts.abs_buttons_via_rel && held != 0 {
        for rel in [true, false] {
            k.buttons = held;
            for name in ["left", "right", "middle"] {
                if held & crate::input::button_mask(name)? != 0 {
                    k.button_up(name, rel)?;
                }
            }
        }
    }
    *opts = new;
    Ok(())
}

fn nap(ms: u64, cancel: &AtomicBool) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(ms) && !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(ms.clamp(1, 10)));
    }
}

fn first_chars(bad: &[char], n: usize) -> String {
    let mut seen: Vec<char> = Vec::new();
    for c in bad {
        if !seen.contains(c) {
            seen.push(*c);
        }
        if seen.len() >= n {
            break;
        }
    }
    seen.iter().map(|c| if c.is_control() { format!("U+{:04X}", *c as u32) } else { c.to_string() }).collect::<Vec<_>>().join(" ")
}

/// Pulsa combinaciones una tras otra y SIEMPRE suelta todo al final (también si falla una).
fn keys_run(k: &mut Kvm, text: &str, emit: &dyn Fn(Event)) -> Result<()> {
    let mut err: Option<Error> = None;
    for combo in text.split_whitespace() {
        if let Err(e) = k.press(combo, 0.05) {
            err = Some(e);
            break;
        }
    }
    let rel = k.release_all().and_then(|_| k.flush());
    if let Some(e) = &err {
        if is_link_error(e) {
            return Err(e.clone());
        }
    }
    emit(Event::JobDone { label: "teclas".into(), summary: format!("enviado: {}", text.trim()), error: err.as_ref().map(|e| e.message().to_string()), cancelled: false });
    rel
}

/// Repite una combinación (Supr/F2...) hasta `secs` o cancelación; suelta todo al acabar.
fn repeat_run(k: &mut Kvm, combo: &str, interval_ms: u32, secs: f32, cancel: &AtomicBool, emit: &dyn Fn(Event)) -> Result<()> {
    cancel.store(false, Ordering::Relaxed);
    let interval = interval_ms.max(10) as u64;
    let total = ((secs.max(0.1) as f64 * 1000.0) / interval as f64).ceil() as usize;
    let (t0, mut n, mut last_emit) = (Instant::now(), 0usize, Instant::now());
    let mut err: Option<Error> = None;
    while n < total && !cancel.load(Ordering::Relaxed) {
        if let Err(e) = k.press(combo, 0.02) {
            err = Some(e);
            break;
        }
        n += 1;
        if last_emit.elapsed() > Duration::from_millis(200) {
            last_emit = Instant::now();
            emit(Event::Job { label: format!("repetir {combo}"), done: n, total });
        }
        nap(interval, cancel);
    }
    let cancelled = cancel.swap(false, Ordering::Relaxed);
    let rel = k.release_all().and_then(|_| k.flush());
    if let Some(e) = &err {
        if is_link_error(e) {
            return Err(e.clone());
        }
    }
    emit(Event::JobDone {
        label: "repetir".into(),
        summary: format!("{combo} x{n} en {:.1} s{}", t0.elapsed().as_secs_f64(), if cancelled { " (parado)" } else { "" }),
        error: err.map(|e| e.message().to_string()),
        cancelled,
    });
    rel
}

/// Teclea el texto por lotes: envía un lote pequeño, espera a que el enlace lo acepte, deja pasar el tiempo configurado y
/// comprueba si el dongle contestó ERR. `err busy` (informe perdido) -> suelta todo y REINTENTA el lote con más pausa
/// (puede duplicar un carácter del lote, nunca se pierde en silencio); cualquier otro ERR (sin host, sin HID...) aborta.
fn paste_run(k: &mut Kvm, job: PasteJob, cancel: &AtomicBool, emit: &dyn Fn(Event)) -> Result<()> {
    cancel.store(false, Ordering::Relaxed);
    let t0 = Instant::now();
    let layout = match crate::layouts::get_layout(&job.layout) {
        Ok(l) => l,
        Err(e) => {
            emit(Event::JobDone { label: "pegar".into(), summary: String::new(), error: Some(e.message().to_string()), cancelled: false });
            return Ok(());
        }
    };
    let (strokes, bad) = layout.text_strokes_lossy(&job.text);
    let total = strokes.len();
    const CHUNK: usize = 4;
    let (mut done, mut retries, mut delay) = (0usize, 0u32, job.per_key_ms as u64);
    let mut last_emit = Instant::now();
    let mut failure: Option<String> = None;
    let mut cancelled = false;
    while done < total {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let end = (done + CHUNK).min(total);
        let mut res: Result<()> = Ok(());
        for (usage, mods) in &strokes[done..end] {
            if let Err(e) = k.tap(*usage, *mods) {
                res = Err(e);
                break;
            }
        }
        if res.is_ok() {
            res = k.t.flush();
        }
        if res.is_ok() {
            nap(delay * (end - done) as u64, cancel);
            res = k.t.poll_error();
        }
        match res {
            Ok(()) => {
                done = end;
                if last_emit.elapsed() > Duration::from_millis(100) {
                    last_emit = Instant::now();
                    emit(Event::Job { label: "pegar".into(), done, total });
                }
            }
            Err(e) if is_link_error(&e) => {
                let _ = k.release_all();
                return Err(e);
            }
            Err(e) if e.message().to_lowercase().contains("busy") && retries < 15 => {
                retries += 1;
                delay = (delay * 2).clamp(5, 40);
                let _ = k.release_all();
                let _ = k.flush();
                nap(30, cancel);
            }
            Err(e) => {
                failure = Some(e.message().to_string());
                break;
            }
        }
    }
    if failure.is_none() && !cancelled {
        failure = k.t.confirm().err().map(|e| e.message().to_string());
    }
    let _ = k.release_all();
    let _ = k.flush();
    let mut summary = format!("{} caracteres en {:.1} s", job.text.chars().count(), t0.elapsed().as_secs_f64());
    if retries > 0 {
        summary.push_str(&format!(", {retries} reintentos por dongle ocupado"));
    }
    if !bad.is_empty() {
        summary.push_str(&format!(", {} NO representables en el layout {} (saltados): {}", bad.len(), layout.name, first_chars(&bad, 8)));
    }
    if cancelled {
        summary.push_str(&format!(" (cancelado a las {done}/{total} pulsaciones)"));
    }
    emit(Event::JobDone { label: "pegar".into(), summary, error: failure, cancelled });
    Ok(())
}

fn status_event(line: &str) -> Option<Event> {
    let m = crate::protocol::parse_status(line).ok()?;
    let b = |n: &str| m.get(n).and_then(|v| v.as_bool()).unwrap_or(false);
    Some(Event::Status {
        host: b("host"),
        hidready: b("hidready"),
        leds: m.get("leds").and_then(|v| v.as_i64()).unwrap_or(0) as u8,
        sd: b("sd"),
        mode: m.get("mode").and_then(|v| v.as_str()).map(String::from),
        boot: m.get("proto").and_then(|v| v.as_str()) == Some("boot"),
    })
}

/// Sin enlace: al agente se le dice (lo que envió sin esperar no puede darse por hecho).
fn refuse_agent(batch: Vec<Cmd>, err: &mut Option<Error>, active: &mut bool) {
    for c in batch {
        if let Cmd::Agent(a) = c {
            if let AgentOp::Send(_) = a.op {
                *active = true;
                err.get_or_insert(Error::Transport("sin enlace con el dongle".into()));
            } else if !matches!(a.op, AgentOp::Release) {
                *active = false;
                a.op.refuse(err.take().unwrap_or_else(|| Error::Transport("sin enlace con el dongle".into())));
            }
        }
    }
}

/// Orden de un agente sobre el enlace de la sesión. `err`: primer error de sus envíos sin espera.
fn agent_run(k: &mut Kvm, c: AgentCmd, err: &mut Option<Error>, active: &mut bool) {
    let stale = c.epoch.0.load(Ordering::SeqCst) != c.epoch.1;
    let lost = || Error::Paused("la persona ha tomado el control en la ventana de RiotKVM: lo pendiente se ha descartado".into());
    match c.op {
        AgentOp::Send(line) => {
            *active = true;
            if stale {
                err.get_or_insert(lost());
            } else if err.is_none() {
                if let Err(e) = k.t.send(&line, false) {
                    *err = Some(e);
                }
            }
        }
        AgentOp::Ask(line, r) => {
            let res = match err.take() {
                Some(e) => Err(e),
                None if stale => Err(lost()),
                None => k.t.send(&line, true).map(|v| v.unwrap_or_default()),
            };
            let _ = r.send(res);
        }
        // lo ya enviado se confirma aunque acabe de perder el control
        AgentOp::Flush(r) => {
            let res = k.t.flush();
            *active = false;
            let _ = r.send(err.take().map_or(res, Err));
        }
        AgentOp::Confirm(r) => {
            let res = k.t.confirm();
            *active = false;
            let _ = r.send(err.take().map_or(res, Err));
        }
        AgentOp::Ping(r) => {
            let _ = r.send(k.t.ping());
        }
        AgentOp::Release => {
            *err = None;
            *active = false;
            // si la persona ya manda, lo del agente se soltó al quitarle el control
            if !stale {
                let _ = k.t.confirm().and_then(|_| k.t.send("kall", false));
            }
        }
    }
}

fn run(connect: &mut Connector, layout: &str, rx: Receiver<Cmd>, wake_tx: Sender<Cmd>, emit: &dyn Fn(Event), cancel: &AtomicBool, mut opts: SessionOpts) {
    let mut kvm: Option<Kvm> = None;
    let mut co = MouseCoalescer::default();
    let mut next_retry = Instant::now();
    let mut next_poll = Instant::now();
    let mut last_err = String::new();
    let mut last_dev_err = Instant::now() - Duration::from_secs(10);
    let mut attempt = 0u32;
    let mut need_status = true;
    let mut led: Option<crate::Led> = None; // lo elegido en esta sesión (se reenvía al reconectar)
    let mut share: Option<Arc<Control>> = None;
    let mut agent_err: Option<Error> = None; // de los envíos sin espera del agente, hasta que lo pregunte
    let mut agent_active = false; // hay envíos del agente sin confirmar
    let mut need_led = true; // leer la luz (y reenviar `led`) tras (re)conectar
    // el transporte avisa (Cmd::Wake) cuando tiene eventos o un error: sin él, el BLE se sondeaba cada 40 ms
    let wake_pending = Arc::new(AtomicBool::new(false));
    let waker: crate::transport::Waker = {
        let p = wake_pending.clone();
        Arc::new(move || {
            if !p.swap(true, Ordering::AcqRel) {
                let _ = wake_tx.send(Cmd::Wake);
            }
        })
    };
    let mut wakes = false; // el transporte actual avisa

    loop {
        if kvm.is_none() && Instant::now() >= next_retry {
            match connect().and_then(|t| Kvm::new(t, layout)) {
                Ok(mut k) => {
                    k.auto_flush = false;
                    wakes = k.t.set_waker(waker.clone());
                    match k.t.link_state() {
                        Some(s) => emit(Event::Link(s)),
                        None => emit(Event::Link(LinkState::Connected { name: k.t.name().to_string(), mtu: 0 })),
                    }
                    if !k.t.self_healing() {
                        let _ = k.release_all();
                        let _ = k.flush();
                    }
                    last_err.clear();
                    attempt = 0;
                    need_status = true;
                    need_led = true;
                    kvm = Some(k);
                    next_poll = Instant::now();
                }
                Err(e) => {
                    // cada intento se avisa (aunque el motivo sea el mismo): si no, el contador de la ventana se congela
                    attempt += 1;
                    last_err = e.message().to_string();
                    emit(Event::Link(LinkState::Reconnecting { attempt, reason: last_err.clone() }));
                    next_retry = Instant::now() + Duration::from_secs(1);
                }
            }
        }
        let healing = kvm.as_ref().map(|k| k.t.self_healing()).unwrap_or(false);
        let due = if kvm.is_some() { next_poll } else { next_retry };
        let mut wait = due.saturating_duration_since(Instant::now());
        if healing {
            // con el enlace caído `next_poll` no avanza (solo se sondea con enlace): sin esto, `wait` es 0 y el hilo
            // gira sin parar (100 % de un núcleo mientras no hay dongle)
            let down = !kvm.as_ref().and_then(|k| k.t.link_state()).map(|s| s.is_connected()).unwrap_or(true);
            if wakes {
                if down {
                    wait = Duration::from_secs(1); // el cambio de enlace llega como aviso
                }
            } else {
                wait = wait.min(Duration::from_millis(40)); // eventos del transporte (estado de enlace, EVT)
                if wait.is_zero() && down {
                    wait = Duration::from_millis(40);
                }
            }
        }
        let mut batch = Vec::new();
        match rx.recv_timeout(wait) {
            Ok(c) => {
                batch.push(c);
                while let Ok(c) = rx.try_recv() {
                    batch.push(c);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        // antes de recoger eventos: lo que llegue a partir de aquí vuelve a avisar
        wake_pending.store(false, Ordering::Release);
        batch.retain(|c| !matches!(c, Cmd::Wake));
        let quit = batch.iter().any(|c| matches!(c, Cmd::Quit));
        // la última `SetOpts` del lote queda vigente aunque no haya enlace (o se corte a mitad de lote)
        let last_opts = batch.iter().rev().find_map(|c| if let Cmd::SetOpts(o) = c { Some(*o) } else { None });
        // la luz elegida sin enlace (o con el enlace caído) no se pierde: se envía al (re)conectar
        if let Some(l) = batch.iter().rev().find_map(|c| if let Cmd::SetLed(l) = c { Some(*l) } else { None }) {
            led = Some(l);
        }
        for c in &batch {
            if let Cmd::Share(s) = c {
                share = Some(s.clone());
            }
        }
        let mut failure: Option<Error> = None;
        if let Some(s) = &share {
            // la persona manda: su primera tecla deja sin efecto lo que el agente tenga en cola y suelta lo que pulsara
            if batch.iter().any(Cmd::is_human) && s.human_input() {
                if let Some(k) = kvm.as_mut() {
                    let _ = k.release_all();
                }
            }
        }
        if let Some(k) = kvm.as_mut() {
            let healing = k.t.self_healing();
            let up = k.t.link_state().map(|s| s.is_connected()).unwrap_or(true);
            let report = |e: Error, failure: &mut Option<Error>, last: &mut Instant| {
                if e.message() == crate::led::UNSUPPORTED {
                    emit(Event::Led(None));
                }
                if e.message() == crate::name::UNSUPPORTED {
                    emit(Event::Name(None));
                }
                if is_link_error(&e) {
                    if !healing {
                        *failure = Some(e);
                    } // BLE: el transporte se reconecta solo; el estado llega por eventos de enlace
                } else if last.elapsed() > Duration::from_millis(500) {
                    *last = Instant::now();
                    emit(Event::DeviceError(e.message().to_string()));
                }
            };
            if up {
                for c in batch {
                    if matches!(c, Cmd::Quit) {
                        continue;
                    }
                    let r = match c {
                        Cmd::Share(_) => Ok(()),
                        Cmd::Agent(a) => {
                            let r = co.flush_into(k);
                            agent_run(k, a, &mut agent_err, &mut agent_active);
                            r
                        }
                        Cmd::Paste(job) => co.flush_into(k).and_then(|_| paste_run(k, job, cancel, emit)),
                        Cmd::Keys(s) | Cmd::Combo(s) => co.flush_into(k).and_then(|_| keys_run(k, &s, emit)),
                        Cmd::Repeat { combo, interval_ms, secs } => co.flush_into(k).and_then(|_| repeat_run(k, &combo, interval_ms, secs, cancel, emit)),
                        Cmd::SetOpts(o) => co.flush_into(k).and_then(|_| switch_opts(k, &mut opts, o)),
                        Cmd::SetLed(l) => {
                            co.flush_into(k).and_then(|_| k.raw(&l.cmd())).map(|_| emit(Event::Led(Some(l))))
                        }
                        Cmd::SetName(n) => co.flush_into(k).and_then(|_| k.set_name(&n)).map(|n| emit(Event::Name(Some(n)))),
                        Cmd::Owners => {
                            emit(Event::Owners(co.flush_into(k).and_then(|_| k.owners()).map_err(|e| e.message().to_string())));
                            Ok(())
                        }
                        Cmd::ForgetOwner(slot) => {
                            let r = co.flush_into(k).and_then(|_| k.raw(&if slot == 0xFF { "forget me".into() } else { format!("forget {slot}") })).and_then(|_| if slot == 0xFF { k.t.flush() } else { k.t.confirm().map(|_| ()) });
                            match r {
                                // tras liberarse a sí mismo el dongle corta: no hay lista que leer
                                Ok(()) if slot != 0xFF => emit(Event::Owners(k.owners().map_err(|e| e.message().to_string()))),
                                Ok(()) => {}
                                Err(e) => emit(Event::Owners(Err(e.message().to_string()))),
                            }
                            Ok(())
                        }
                        Cmd::SetMode(m) => co
                            .flush_into(k)
                            .and_then(|_| k.release_all())
                            .and_then(|_| k.raw(&format!("mode {}", m.to_ascii_lowercase())))
                            .and_then(|_| k.t.flush())
                            .map(|_| next_poll = Instant::now()),
                        other => apply(k, &mut co, other, opts),
                    };
                    if let Err(e) = r {
                        report(e, &mut failure, &mut last_dev_err);
                        if failure.is_some() {
                            break;
                        }
                    }
                }
                if failure.is_none() {
                    if let Err(e) = co.flush_into(k).and_then(|_| if healing { k.t.poll_error() } else { k.flush() }) {
                        if agent_active {
                            agent_err.get_or_insert(e.clone());
                        }
                        report(e, &mut failure, &mut last_dev_err);
                    }
                }
            } else {
                co = MouseCoalescer::default(); // enlace caído: la entrada no se acumula
                refuse_agent(batch, &mut agent_err, &mut agent_active);
            }
            for ev in k.t.poll_events() {
                match ev {
                    TEvent::Link(s) => {
                        if s.is_connected() {
                            need_status = true;
                            need_led = true;
                            next_poll = Instant::now();
                        }
                        emit(Event::Link(s));
                    }
                    TEvent::StatusLine(l) => {
                        if let Some(e) = status_event(&l) {
                            emit(e);
                        }
                    }
                    TEvent::Rtt(us) => emit(Event::Rtt(us)),
                    TEvent::Security(i) => emit(Event::Security(i)),
                    TEvent::Paired(r) => emit(Event::Paired(r)),
                }
            }
            if failure.is_none() && need_led && up {
                need_led = false;
                // reenviar lo elegido en la sesión (el dongle lo guarda, pero pudo cambiarlo otro cliente) y leer el estado
                let sent = match led {
                    Some(l) => k.raw(&l.cmd()).is_ok(),
                    None => false,
                };
                match k.info() {
                    Ok(r) => {
                        let cur = crate::Led::from_info_reply(&r);
                        // BLE: INFO puede leerse antes de que el dongle procese SET_LED; vale lo enviado si lo admite
                        emit(Event::Led(if sent && cur.is_some() { led } else { cur }));
                        emit(Event::Name(crate::name::renameable(&r)));
                        emit(Event::Firmware(crate::FwVersion::from_info_reply(&r)));
                    }
                    Err(e) if is_link_error(&e) && !healing => failure = Some(e),
                    Err(_) => {}
                }
            }
            if failure.is_none() && Instant::now() >= next_poll && up {
                next_poll = Instant::now() + Duration::from_secs(1);
                if healing {
                    // BLE: ping con secuencia (RTT) y, tras (re)conectar, una lectura de estado
                    let _ = k.t.ping_nowait(); // sin esperar el pong: el RTT llega como evento y la entrada no se frena
                    if need_status {
                        if let Ok(m) = k.raw(&crate::protocol::status()) {
                            if let Some(e) = status_event(&m) {
                                emit(e);
                                need_status = false;
                            }
                        }
                    }
                } else {
                    let t = Instant::now();
                    match k.raw(&crate::protocol::status()) {
                        Ok(line) => {
                            if let Some(e) = status_event(&line) {
                                emit(e);
                            }
                            emit(Event::Rtt(t.elapsed().as_micros() as u64));
                        }
                        Err(e) if is_link_error(&e) => failure = Some(e),
                        Err(_) => {}
                    }
                }
            }
        } else {
            // sin conexión la entrada se descarta (no se acumula para reproducirla luego)
            co = MouseCoalescer::default();
            refuse_agent(batch, &mut agent_err, &mut agent_active);
        }
        if let Some(o) = last_opts {
            opts = o;
        }
        if let Some(e) = failure {
            if let Some(mut k) = kvm.take() {
                let _ = k.t.close();
            }
            co = MouseCoalescer::default();
            last_err = e.message().to_string();
            attempt += 1;
            emit(Event::Link(LinkState::Reconnecting { attempt, reason: last_err.clone() }));
            next_retry = Instant::now() + Duration::from_millis(500);
        }
        if quit {
            break;
        }
    }
    if let Some(mut k) = kvm {
        let _ = k.release_all();
        let _ = k.flush();
        let _ = k.t.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{MockHandle, MockTransport};
    use std::sync::{Arc, Mutex};

    fn wait_until(f: impl Fn() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(20), "timeout");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn mock_session() -> (Session, MockHandle) {
        let (m, h) = MockTransport::with_handle();
        let slot = Arc::new(Mutex::new(Some(m)));
        let s = Session::spawn(
            Box::new(move || match slot.lock().unwrap().take() {
                Some(m) => Ok(Box::new(m) as Box<dyn Transport>),
                None => Err(Error::DeviceNotFound("no hay dongle".into())),
            }),
            "es",
            None,
        )
        .unwrap();
        (s, h)
    }

    #[test]
    fn connects_polls_status_and_sends_in_order() {
        std::env::set_var("RIOTKVM_ABS_BUTTONS", "abs"); // estas pruebas miden el camino absoluto original
        let (s, h) = mock_session();
        let ev = s.events.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(matches!(ev, Event::Link(LinkState::Connected { .. })));
        let ev = s.events.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(ev, Event::Led(Some(crate::Led::Auto)), "al conectar lee la luz de `info`");
        let ev = s.events.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(ev, Event::Name(Some("RiotKVM".into())), "y el nombre");
        let ev = s.events.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(ev, Event::Firmware(None), "y la versión del firmware (el mock dice fw=mock: no es semver)");
        let ev = s.events.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(matches!(ev, Event::Status { host: true, hidready: true, .. }), "{ev:?}");
        s.send(Cmd::Key { usage: 0x04, down: true });
        s.send(Cmd::Key { usage: 0x04, down: false });
        s.send(Cmd::Button { name: "left", down: true, rel: false });
        s.send(Cmd::Button { name: "left", down: false, rel: false });
        wait_until(|| h.lock().abs_buttons == 0 && h.lock().sent.iter().filter(|l| l.starts_with("mba")).count() >= 2);
        let st = h.lock();
        let seq: Vec<&str> = st.sent.iter().map(String::as_str).filter(|l| !l.starts_with("status") && *l != "kall" && *l != "info" && !l.starts_with("mbr 0") && *l != "mba 0").collect();
        assert_eq!(seq, ["kd 0x04", "ku 0x04", "mba 1"]);
    }

    #[test]
    fn mouse_moves_coalesce_and_keep_order_around_buttons() {
        std::env::set_var("RIOTKVM_ABS_BUTTONS", "abs"); // estas pruebas miden el camino absoluto original
        let (s, h) = mock_session();
        let _ = s.events.recv_timeout(Duration::from_secs(20));
        // Determinista: el hilo de sesión queda ocupado en una repetición (no drena la cola hasta que se cancela); se encola
        // toda la ráfaga y SOLO entonces se cancela, así que se drena en un único lote sin depender de ningún reloj.
        s.send(Cmd::Repeat { combo: "f2".into(), interval_ms: 20, secs: 120.0 });
        wait_until(|| h.lock().sent.iter().any(|l| l.starts_with("kd")));
        for i in 0..100 {
            s.send(Cmd::MouseAbs { x: i, y: 2 * i });
        }
        s.send(Cmd::Button { name: "left", down: true, rel: false });
        for i in 0..50 {
            s.send(Cmd::MouseRel { dx: 1, dy: -1 });
            let _ = i;
        }
        s.send(Cmd::Button { name: "left", down: false, rel: false });
        s.cancel_job();
        wait_until(|| {
            let st = h.lock();
            st.sent.iter().position(|l| l == "mba 1").map(|d| st.sent[d..].iter().any(|l| l == "mba 0")).unwrap_or(false)
        });
        let st = h.lock();
        let ma: Vec<_> = st.sent.iter().filter(|l| l.starts_with("ma ")).collect();
        // un lote: una sola orden `ma` antes del botón y una tras él (la última posición), nunca 100
        assert!(ma.len() <= 4, "no se agrupó el movimiento absoluto: {}", ma.len());
        assert_eq!(st.abs_pos, (99, 198), "debe quedar la última posición");
        assert_eq!(st.rel_total, [50, -50], "no se pierde movimiento relativo");
        // el orden pulsar/soltar se conserva
        let pos_down = st.sent.iter().position(|l| l == "mba 1").unwrap();
        let pos_up = st.sent.iter().rposition(|l| l == "mba 0").unwrap();
        assert!(pos_down < pos_up);
    }

    struct Dead;
    impl Transport for Dead {
        fn name(&self) -> &str {
            "dead"
        }
        fn send(&mut self, _l: &str, wait: bool) -> Result<Option<String>> {
            if wait {
                Err(Error::Transport("puerto desaparecido".into()))
            } else {
                Ok(None)
            }
        }
        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
        fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn reconnects_after_link_failure() {
        let n = Arc::new(Mutex::new(0));
        let s = Session::spawn(
            Box::new(move || {
                let mut c = n.lock().unwrap();
                *c += 1;
                match *c {
                    1 => Ok(Box::new(Dead) as Box<dyn Transport>),
                    2 => Err(Error::DeviceNotFound("desenchufado".into())),
                    _ => Ok(Box::new(MockTransport::new()) as Box<dyn Transport>),
                }
            }),
            "us",
            None,
        )
        .unwrap();
        let mut seen = Vec::new();
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(30) {
            if let Ok(e) = s.events.recv_timeout(Duration::from_millis(100)) {
                let done = matches!(e, Event::Status { .. }) && seen.iter().filter(|x: &&String| x.starts_with('C')).count() >= 2;
                seen.push(match &e {
                    Event::Link(LinkState::Connected { .. }) => "C".to_string(),
                    Event::Link(LinkState::Reconnecting { .. }) => "D".to_string(),
                    other => format!("{other:?}"),
                });
                if done {
                    break;
                }
            }
        }
        // conecta, cae, no encuentra, vuelve a conectar y sondea
        let seq: String = seen.iter().filter(|x| x.len() == 1).cloned().collect();
        assert_eq!(seq, "CDDC", "{seen:?}");
    }

    #[test]
    fn combo_and_type_use_target_layout() {
        let (s, h) = mock_session();
        let _ = s.events.recv_timeout(Duration::from_secs(20));
        s.send(Cmd::Combo("ctrl+alt+del".into()));
        wait_until(|| h.lock().sent.iter().any(|l| l == "ku 0xE0"));
        let st = h.lock();
        let kd: Vec<u8> = st.kd_usages();
        assert_eq!(kd, [0xE0, 0xE2, 0x4C]);
    }

    #[test]
    fn works_over_simulated_ble_with_state_events_and_reconnection() {
        std::env::set_var("RIOTKVM_ABS_BUTTONS", "abs"); // estas pruebas miden el camino absoluto original
        use crate::transport::ble::BleOptions;
        let slot: Arc<Mutex<Option<(crate::transport::ble::BleTransport, crate::ble_v1::sim::Sim, crate::transport::ble::mockble::MockDongle)>>> =
            Arc::new(Mutex::new(Some(crate::transport::select::ble_sim(BleOptions { backoff: vec![Duration::from_millis(5)], ..BleOptions::default() }))));
        let (sim, link) = {
            let g = slot.lock().unwrap();
            let t = g.as_ref().unwrap();
            (t.1.clone(), t.2.clone())
        };
        let s2 = slot.clone();
        let s = Session::spawn(
            Box::new(move || match s2.lock().unwrap().take() {
                Some((t, _, _)) => Ok(Box::new(t) as Box<dyn Transport>),
                None => Err(Error::DeviceNotFound("ya consumido".into())),
            }),
            "es",
            None,
        )
        .unwrap();
        // eventos: enlace conectado, estado del dongle (LEDs/modo/host), RTT por ping
        let mut got_link = false;
        let mut got_status = false;
        let mut got_rtt = false;
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(30) && !(got_link && got_status && got_rtt) {
            match s.events.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::Link(LinkState::Connected { .. })) => got_link = true,
                Ok(Event::Status { host: true, hidready: true, mode: Some(m), .. }) => {
                    assert_eq!(m, "C");
                    got_status = true
                }
                Ok(Event::Rtt(_)) => got_rtt = true,
                _ => {}
            }
        }
        assert!(got_link && got_status && got_rtt, "{got_link} {got_status} {got_rtt}");
        // entrada: tecla + movimiento + botón llegan al dongle simulado en orden y con el estado correcto
        s.send(Cmd::Key { usage: 0x04, down: true });
        s.send(Cmd::MouseAbs { x: 100, y: 200 });
        s.send(Cmd::Button { name: "left", down: true, rel: false });
        wait_until(|| sim.state().buttons_abs == 1);
        let st = sim.state();
        assert!(st.keys.contains(&4));
        assert_eq!(st.abs, (100, 200));
        // se pierde el enlace: el dongle suelta todo (lo hace el firmware; aquí RELEASE_ALL al reconectar) y el cliente vuelve solo
        link.drop_link("flasheo");
        let t = Instant::now();
        let mut reconnecting = false;
        let mut back = false;
        while t.elapsed() < Duration::from_secs(30) && !back {
            match s.events.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::Link(LinkState::Reconnecting { .. })) => reconnecting = true,
                Ok(Event::Link(LinkState::Connected { .. })) if reconnecting => back = true,
                _ => {}
            }
        }
        assert!(reconnecting && back);
        s.send(Cmd::Key { usage: 0x05, down: true });
        wait_until(|| sim.state().keys.contains(&5));
    }

    /// Modo ABSOLUTO: un clic (down+up sin movimiento entre medias) llega siempre, en la posición del clic y en orden,
    /// aunque haya una tormenta de movimiento alrededor (fusión de 7 ms del hilo BLE y fusión de la sesión).
    #[test]
    fn absolute_click_is_never_lost_or_reordered_by_motion_merging() {
        abs_click_rounds(false); // camino original: botones por el informe absoluto (RIOTKVM_ABS_BUTTONS=abs)
    }

    /// Workaround por defecto: ma x y -> mbr 1 -> ma x y -> mbr 0 (los botones salen por el ratón relativo).
    #[test]
    fn absolute_click_via_relative_buttons_default() {
        abs_click_rounds(true);
    }

    fn abs_click_rounds(via_rel: bool) {
        use crate::ble_v1::{split_records, BUTTONS_ABS, BUTTONS_REL, MOUSE_ABS};
        use crate::transport::ble::BleOptions;
        let btn_op = if via_rel { BUTTONS_REL } else { BUTTONS_ABS };
        let (t, _sim, link) = crate::transport::select::ble_sim(BleOptions::default());
        let slot = Arc::new(Mutex::new(Some(t)));
        let s = Session::spawn_with(
            Box::new(move || slot.lock().unwrap().take().map(|t| Box::new(t) as Box<dyn Transport>).ok_or(Error::DeviceNotFound("consumido".into()))),
            "es",
            None,
            SessionOpts { abs_buttons_via_rel: via_rel },
        )
        .unwrap();
        wait_link(&s);
        let parse = |link: &crate::transport::ble::mockble::MockDongle| -> Vec<(u8, Vec<u8>)> {
            link.writes().iter().flat_map(|w| split_records(w).0.into_iter().map(|(o, p)| (o, p.to_vec())).collect::<Vec<_>>()).collect()
        };
        for round in 0..30i64 {
            // movimiento, clic sin movimiento entre down y up, más movimiento: todo pegado (sin esperas)
            for i in 0..20 {
                s.send(Cmd::MouseAbs { x: 1000 + i, y: 2000 });
            }
            s.send(Cmd::MouseAbs { x: 5000 + round, y: 6000 });
            s.send(Cmd::Button { name: "left", down: true, rel: false });
            s.send(Cmd::Button { name: "left", down: false, rel: false });
            for i in 0..20 {
                s.send(Cmd::MouseAbs { x: 7000 + i, y: 8000 });
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        wait_until(|| parse(&link).iter().filter(|(o, p)| *o == btn_op && p == &[0]).count() >= 30);
        let recs = parse(&link);
        let downs: Vec<usize> = recs.iter().enumerate().filter(|(_, (o, p))| *o == btn_op && p == &[1]).map(|(i, _)| i).collect();
        let ups: Vec<usize> = recs.iter().enumerate().filter(|(_, (o, p))| *o == btn_op && p == &[0]).map(|(i, _)| i).collect();
        assert_eq!(downs.len(), 30, "botón abajo perdido");
        assert_eq!(ups.len(), 30, "botón arriba perdido");
        for (d, u) in downs.iter().zip(&ups) {
            assert!(d < u, "down después de up");
            // el clic va en su posición: el último MOUSE_ABS antes del down es el de (5000+round, 6000)
            let last_abs = recs[..*d].iter().rev().find(|(o, _)| *o == MOUSE_ABS).expect("movimiento antes del clic");
            let (x, y) = (u16::from_le_bytes([last_abs.1[0], last_abs.1[1]]), u16::from_le_bytes([last_abs.1[2], last_abs.1[3]]));
            assert!((5000..5030).contains(&(x as i64)) && y == 6000, "clic fuera de posición: ({x},{y})");
        }
    }

    // ---------- pegado de texto, envío de teclas y repetición (BLE simulado) ----------

    type SimRig = (Session, crate::ble_v1::sim::Sim, crate::transport::ble::mockble::MockDongle);

    fn sim_rig(layout: &str) -> SimRig {
        use crate::transport::ble::BleOptions;
        let (t, sim, link) = crate::transport::select::ble_sim(BleOptions::default());
        let slot = Arc::new(Mutex::new(Some(t)));
        let s = Session::spawn_with(
            Box::new(move || slot.lock().unwrap().take().map(|t| Box::new(t) as Box<dyn Transport>).ok_or(Error::DeviceNotFound("consumido".into()))),
            layout,
            None,
            SessionOpts { abs_buttons_via_rel: true },
        )
        .unwrap();
        wait_link(&s);
        (s, sim, link)
    }

    /// Espera (hasta 20 s) al evento de enlace conectado de la sesión.
    fn wait_link(s: &Session) {
        let t0 = Instant::now();
        loop {
            match s.events.recv_timeout(Duration::from_millis(50)) {
                Ok(Event::Link(LinkState::Connected { .. })) => return,
                _ => assert!(t0.elapsed() < Duration::from_secs(20), "la sesión no conectó"),
            }
        }
    }

    fn records(link: &crate::transport::ble::mockble::MockDongle) -> Vec<(u8, Vec<u8>)> {
        link.writes().iter().flat_map(|w| crate::ble_v1::split_records(w).0.into_iter().map(|(o, p)| (o, p.to_vec())).collect::<Vec<_>>()).collect()
    }

    fn wait_done(s: &Session, secs: u64) -> (String, Option<String>, bool) {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(secs) {
            if let Ok(Event::JobDone { summary, error, cancelled, .. }) = s.events.recv_timeout(Duration::from_millis(50)) {
                return (summary, error, cancelled);
            }
        }
        panic!("el trabajo no terminó en {secs} s");
    }

    fn typed_usages(link: &crate::transport::ble::mockble::MockDongle) -> Vec<u8> {
        records(link).into_iter().filter(|(o, p)| *o == crate::ble_v1::KEY_DOWN && !(0xE0..=0xE7).contains(&p[0])).map(|(_, p)| p[0]).collect()
    }

    /// Texto largo (varios KB, con saltos de línea CRLF, tabuladores y caracteres del layout es): todas las pulsaciones
    /// llegan, en orden, sin pérdidas ni ERR, y al final no queda nada pulsado.
    #[test]
    fn long_paste_arrives_complete_and_in_order() {
        let (s, sim, link) = sim_rig("es");
        let mut text = String::new();
        let mut i = 0;
        while text.len() < 9000 {
            text.push_str(&format!("línea {i}: ñandú ¿qué? @#~|\\{{}}[] 0123456789\tfin\r\n"));
            i += 1;
        }
        let lay = crate::layouts::get_layout("es").unwrap();
        let (strokes, bad) = lay.text_strokes_lossy(&text);
        assert!(bad.is_empty(), "{bad:?}");
        let expected: Vec<u8> = strokes.iter().map(|(u, _)| *u as u8).collect();
        s.send(Cmd::Paste(PasteJob { text: text.clone(), layout: "es".into(), per_key_ms: 0 }));
        let (summary, error, cancelled) = wait_done(&s, 60);
        assert!(error.is_none() && !cancelled, "{summary} {error:?}");
        assert_eq!(typed_usages(&link), expected, "orden o pérdida");
        // cada KEY_DOWN tiene su KEY_UP y no queda nada pulsado
        let recs = records(&link);
        let downs = recs.iter().filter(|(o, _)| *o == crate::ble_v1::KEY_DOWN).count();
        let ups = recs.iter().filter(|(o, _)| *o == crate::ble_v1::KEY_UP).count();
        assert_eq!(downs, ups);
        assert!(sim.state().keys.is_empty(), "teclas pegadas");
        assert!(!summary.contains("NO representables"));
    }

    /// Los no representables se cuentan y listan, y el resto sí se teclea.
    #[test]
    fn paste_reports_unrepresentable_characters() {
        let (s, _sim, link) = sim_rig("us");
        s.send(Cmd::Paste(PasteJob { text: "a漢b€c".into(), layout: "us".into(), per_key_ms: 0 }));
        let (summary, error, _) = wait_done(&s, 10);
        assert!(error.is_none());
        assert!(summary.contains("2 NO representables") && summary.contains("漢") && summary.contains("€"), "{summary}");
        assert_eq!(typed_usages(&link), vec![0x04, 0x05, 0x06]); // a b c
    }

    #[test]
    fn paste_can_be_cancelled_and_releases_everything() {
        let (s, sim, link) = sim_rig("us");
        s.send(Cmd::Paste(PasteJob { text: "x".repeat(2000), layout: "us".into(), per_key_ms: 10 }));
        wait_until(|| typed_usages(&link).len() >= 8);
        s.cancel_job();
        let (summary, error, cancelled) = wait_done(&s, 10);
        assert!(cancelled && error.is_none(), "{summary}");
        let n = typed_usages(&link).len();
        assert!(n > 0 && n < 2000, "{n}");
        assert!(sim.state().keys.is_empty());
        assert!(records(&link).iter().any(|(o, _)| *o == crate::ble_v1::RELEASE_ALL));
    }

    /// Un ERR "busy" del dongle durante el pegado: se suelta todo y se reintenta el lote (se avisa en el resumen).
    #[test]
    fn paste_retries_on_busy_error() {
        let (s, _sim, link) = sim_rig("us");
        s.send(Cmd::Paste(PasteJob { text: "abcdefghijklmnopqrstuvwxyz".into(), layout: "us".into(), per_key_ms: 20 }));
        wait_until(|| !typed_usages(&link).is_empty());
        link.notify(&crate::ble_v1::record(crate::ble_v1::ERR, &[crate::ble_v1::KEY_DOWN, 1])); // BUSY
        let (summary, error, cancelled) = wait_done(&s, 20);
        assert!(error.is_none() && !cancelled, "{summary} {error:?}");
        assert!(summary.contains("reintentos"), "{summary}");
        // ningún carácter se pierde (puede haber alguno repetido por el reintento)
        let got = typed_usages(&link);
        for u in 0x04u8..=0x1D {
            assert!(got.contains(&u), "falta el uso {u:#x}");
        }
    }

    /// Un ERR que no es "busy" (sin host / sin HID) aborta con mensaje en vez de teclear a ciegas.
    #[test]
    fn paste_aborts_on_non_busy_error() {
        let (s, sim, _link) = sim_rig("us");
        sim.set_flags(0); // host no enumerado (el simulado lo aplica ya a las siguientes órdenes)
        s.send(Cmd::Paste(PasteJob { text: "x".repeat(400), layout: "us".into(), per_key_ms: 5 }));
        let (_, error, _) = wait_done(&s, 20);
        assert!(error.is_some(), "debía abortar con error");
    }

    #[test]
    fn keys_sequence_releases_everything_and_reports() {
        let (s, sim, link) = sim_rig("es");
        s.send(Cmd::Keys("ctrl+alt+del alt+f4 enter".into()));
        let (summary, error, _) = wait_done(&s, 10);
        assert!(error.is_none() && summary.contains("ctrl+alt+del"), "{summary}");
        let downs: Vec<u8> = records(&link).into_iter().filter(|(o, _)| *o == crate::ble_v1::KEY_DOWN).map(|(_, p)| p[0]).collect();
        for u in [0xE0u8, 0xE2, 0x4C, 0x3D, 0x28] {
            assert!(downs.contains(&u), "falta {u:#x} en {downs:x?}");
        }
        assert!(sim.state().keys.is_empty());
        // combinación inválida: error claro y también se suelta todo
        s.send(Cmd::Keys("ctrl+zzz".into()));
        let (_, error, _) = wait_done(&s, 10);
        assert!(error.is_some());
        assert!(sim.state().keys.is_empty());
        assert!(records(&link).iter().any(|(o, _)| *o == crate::ble_v1::RELEASE_ALL));
    }

    #[test]
    fn repeat_presses_many_times_and_stops_on_cancel() {
        let (s, sim, link) = sim_rig("us");
        s.send(Cmd::Repeat { combo: "f2".into(), interval_ms: 20, secs: 0.4 });
        let (summary, error, cancelled) = wait_done(&s, 10);
        assert!(error.is_none() && !cancelled, "{summary}");
        let n = typed_usages(&link).iter().filter(|u| **u == 0x3B).count();
        assert!((8..=21).contains(&n), "{n} pulsaciones de F2 ({summary})");
        s.send(Cmd::Repeat { combo: "del".into(), interval_ms: 20, secs: 60.0 });
        wait_until(|| typed_usages(&link).iter().filter(|u| **u == 0x4C).count() >= 3);
        s.cancel_job();
        let (_, error, cancelled) = wait_done(&s, 10);
        assert!(cancelled && error.is_none());
        assert!(sim.state().keys.is_empty());
    }

    #[test]
    fn set_layout_changes_what_paste_uses_and_text_command() {
        let (s, _sim, link) = sim_rig("us");
        s.send(Cmd::SetLayout("de".into()));
        s.send(Cmd::Type("z".into()));
        wait_until(|| !typed_usages(&link).is_empty());
        // en de la z está en la tecla Y de EE. UU. (0x1C)
        assert_eq!(typed_usages(&link), vec![0x1C]);
    }

    // ---------- compatibilidad con el SO destino: camino de los clics en caliente ----------

    /// Mapeo SO -> camino, comprobado con hardware: macOS por el informe absoluto; Linux (X11 y Wayland) y Windows por el relativo.
    #[test]
    fn target_os_maps_to_click_path() {
        assert!(!TargetOs::Macos.abs_buttons_via_rel());
        assert!(TargetOs::LinuxWayland.abs_buttons_via_rel());
        assert!(TargetOs::LinuxX11.abs_buttons_via_rel());
        assert_eq!(TargetOs::parse("fedora"), Some(TargetOs::LinuxWayland), "target.txt viejo");
        assert_eq!(TargetOs::parse("linux"), Some(TargetOs::LinuxWayland), "target.txt viejo");
        assert!(TargetOs::Windows.abs_buttons_via_rel());
        assert_eq!(TargetOs::Macos.opts(), SessionOpts { abs_buttons_via_rel: false });
        for os in TargetOs::ALL {
            assert_eq!(TargetOs::parse(os.name()), Some(os), "{os:?}");
        }
        assert_eq!(TargetOs::parse(" Mac "), Some(TargetOs::Macos));
        assert_eq!(TargetOs::parse("beos"), None);
        assert!(!parse_abs_buttons("abs"));
        assert!(parse_abs_buttons("rel"));
    }

    /// Luz: se aplica en orden entre teclas, se confirma con `Event::Led`, se reenvía al reconectar el BLE y un
    /// firmware viejo (UNKNOWN_OP) da `Event::Led(None)` + el aviso de actualizar.
    #[test]
    fn set_led_in_order_resent_on_reconnect_and_old_firmware() {
        let (s, sim, link) = sim_rig("us");
        let red = crate::Led::Color { rgb: [255, 0, 0], bright: 50 };
        s.send(Cmd::Key { usage: 0x04, down: true });
        s.send(Cmd::SetLed(red));
        s.send(Cmd::Key { usage: 0x04, down: false });
        let wait_led = |want: Option<crate::Led>| {
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(20) {
                if let Ok(Event::Led(l)) = s.events.recv_timeout(Duration::from_millis(50)) {
                    if l == want {
                        return;
                    }
                }
            }
            panic!("no llegó Event::Led({want:?})");
        };
        wait_led(Some(red));
        wait_until(|| sim.state().log.iter().any(|(op, _)| *op == crate::ble_v1::KEY_UP));
        let ops: Vec<u8> = sim.state().log.iter().map(|(op, _)| *op).filter(|op| [0x01, 0x02, 0x13].contains(op)).collect();
        assert_eq!(ops, [0x01, 0x13, 0x02], "SET_LED en su sitio de la cola");
        assert_eq!(sim.state().led, Some([1, 255, 0, 0, 50]));
        // otro cliente lo cambia y el enlace se corta: al volver, se reenvía lo elegido en la sesión
        sim.0.lock().unwrap().led = Some([0, 0, 0, 0, 0]);
        link.drop_link("reinicio simulado");
        wait_led(Some(red));
        wait_until(|| sim.state().led == Some([1, 255, 0, 0, 50]));
        // firmware viejo
        sim.0.lock().unwrap().led = None;
        s.send(Cmd::SetLed(crate::Led::Off));
        wait_led(None);
    }

    /// Modo del dongle: `SetMode` suelta todo, envía SET_MODE y el estado nuevo llega en `Event::Status`.
    #[test]
    fn set_mode_releases_and_switches() {
        let (s, sim, _link) = sim_rig("us");
        s.send(Cmd::Key { usage: 0x04, down: true });
        s.send(Cmd::SetMode('A'));
        wait_until(|| sim.state().mode == 0);
        let ops: Vec<u8> = sim.state().log.iter().map(|(op, _)| *op).collect();
        let set = ops.iter().position(|&o| o == crate::ble_v1::SET_MODE).expect("SET_MODE enviado");
        assert!(ops[..set].iter().any(|&o| o != crate::ble_v1::KEY_DOWN), "algo se suelta antes del cambio: {ops:?}");
        s.send(Cmd::SetMode('C'));
        wait_until(|| sim.state().mode == 2);
    }

    /// Nombre: se lee al conectar, `SetName` lo aplica (y se ve en el nombre del enlace al reconectar) y un firmware
    /// anterior a 1.3.0 da `Event::Name(None)` + el aviso de actualizar.
    #[test]
    fn set_name_reported_on_connect_and_old_firmware() {
        let (s, sim, link) = sim_rig("us");
        let wait_name = |want: Option<&str>| {
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(20) {
                if let Ok(Event::Name(n)) = s.events.recv_timeout(Duration::from_millis(50)) {
                    if n.as_deref() == want {
                        return;
                    }
                }
            }
            panic!("no llegó Event::Name({want:?})");
        };
        wait_name(Some("RiotKVM"));
        s.send(Cmd::SetName("Rack3".into()));
        wait_name(Some("Rack3"));
        assert_eq!(sim.state().name.as_deref(), Some("Rack3"));
        link.drop_link("reinicio simulado");
        let t0 = Instant::now();
        loop {
            if let Ok(Event::Link(LinkState::Connected { name, .. })) = s.events.recv_timeout(Duration::from_millis(50)) {
                assert_eq!(name, "Rack3", "el nombre del enlace sale de INFO");
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "no reconectó");
        }
        sim.0.lock().unwrap().name = None;
        s.send(Cmd::SetName("Otro".into()));
        wait_name(None);
    }

    fn sim_rig_opts(via_rel: bool) -> SimRig {
        use crate::transport::ble::BleOptions;
        let (t, sim, link) = crate::transport::select::ble_sim(BleOptions::default());
        let slot = Arc::new(Mutex::new(Some(t)));
        let s = Session::spawn_with(
            Box::new(move || slot.lock().unwrap().take().map(|t| Box::new(t) as Box<dyn Transport>).ok_or(Error::DeviceNotFound("consumido".into()))),
            "us",
            None,
            SessionOpts { abs_buttons_via_rel: via_rel },
        )
        .unwrap();
        wait_link(&s);
        (s, sim, link)
    }

    /// `SetOpts` en mitad de un ÚNICO lote: el clic anterior sale por el relativo en su posición, el posterior por el
    /// absoluto en la suya; el movimiento no se fusiona a través de los botones y la rueda sigue el camino vigente.
    /// (Dos `ma` seguidos sin botón entre medias sí pueden fusionarse en el hilo BLE: el cambio no viaja al dongle.)
    #[test]
    fn set_opts_switches_click_path_live_in_order() {
        use crate::ble_v1::{BUTTONS_ABS, BUTTONS_REL, MOUSE_ABS, MOUSE_REL};
        let (s, sim, link) = sim_rig_opts(true);
        // lote determinista: el hilo queda ocupado en una repetición; se encola todo y luego se cancela
        s.send(Cmd::Repeat { combo: "f2".into(), interval_ms: 20, secs: 120.0 });
        wait_until(|| typed_usages(&link).contains(&0x3B));
        for i in 0..10 {
            s.send(Cmd::MouseAbs { x: 100 + i, y: 100 });
        }
        s.send(Cmd::MouseAbs { x: 1111, y: 2222 });
        s.send(Cmd::Button { name: "left", down: true, rel: false });
        s.send(Cmd::Button { name: "left", down: false, rel: false });
        s.send(Cmd::Wheel { amount: 1, rel: false });
        s.send(Cmd::MouseAbs { x: 3000, y: 3000 });
        s.send(Cmd::SetOpts(TargetOs::Macos.opts()));
        s.send(Cmd::MouseAbs { x: 3333, y: 4444 });
        s.send(Cmd::Button { name: "left", down: true, rel: false });
        s.send(Cmd::Button { name: "left", down: false, rel: false });
        s.send(Cmd::Wheel { amount: -1, rel: false });
        s.cancel_job();
        wait_until(|| records(&link).iter().filter(|(o, p)| *o == BUTTONS_ABS && p == &[0]).count() >= 2);
        // la última orden (rueda -1 por el absoluto) también tiene que haber llegado antes de mirar el estado
        wait_until(|| records(&link).iter().any(|(o, p)| *o == MOUSE_ABS && p.len() == 6 && p[4] == 0xFF));
        // (la repetición suelta todo al acabar: RELEASE_ALL; los `[0]` de botones de esa suelta no cuentan como clic)
        let recs: Vec<_> = records(&link).into_iter().filter(|(o, _)| [BUTTONS_ABS, BUTTONS_REL, MOUSE_ABS, MOUSE_REL].contains(o)).collect();
        let pos = |want: (u8, &[u8])| recs.iter().position(|(o, p)| *o == want.0 && p.as_slice() == want.1).unwrap_or_else(|| panic!("falta {want:?} en {recs:?}"));
        let xy = |i: usize| (u16::from_le_bytes([recs[i].1[0], recs[i].1[1]]), u16::from_le_bytes([recs[i].1[2], recs[i].1[3]]));
        // primer clic por el relativo, precedido por su posición
        let d1 = pos((BUTTONS_REL, &[1]));
        let m1 = recs[..d1].iter().rposition(|(o, _)| *o == MOUSE_ABS).expect("movimiento antes del primer clic");
        assert_eq!(xy(m1), (1111, 2222));
        // segundo clic por el absoluto, después del primero, precedido por SU posición (no fusionada con 3000,3000)
        let d2 = pos((BUTTONS_ABS, &[1]));
        assert!(d2 > d1, "el orden del cambio no se respeta");
        let m2 = recs[..d2].iter().rposition(|(o, _)| *o == MOUSE_ABS).unwrap();
        assert_eq!(xy(m2), (3333, 4444));
        assert!(!recs[d1 + 1..].iter().any(|(o, p)| *o == BUTTONS_REL && p == &[1]), "un clic tras el cambio salió por el relativo");
        let st = sim.state();
        assert_eq!((st.buttons_abs, st.buttons_rel), (0, 0));
        assert_eq!(st.wheel_total, 0, "rueda: +1 por el relativo y -1 después");
        assert!(recs[d1..d2].iter().any(|(o, p)| *o == MOUSE_REL && p.len() == 4 && p[2] == 1), "la primera rueda debía ir por el relativo");
        assert!(recs[d2..].iter().any(|(o, p)| *o == MOUSE_ABS && p.len() == 6 && p[4] == 0xFF), "la segunda rueda debía ir por el absoluto");
    }

    /// Cambiar de camino con un botón mantenido lo suelta (por los dos informes) en vez de dejarlo pegado en el destino.
    #[test]
    fn set_opts_releases_held_buttons_on_both_paths() {
        let (s, sim, _link) = sim_rig_opts(false);
        s.send(Cmd::MouseAbs { x: 10, y: 10 });
        s.send(Cmd::Button { name: "left", down: true, rel: false });
        wait_until(|| sim.state().buttons_abs == 1);
        s.send(Cmd::SetOpts(SessionOpts { abs_buttons_via_rel: true }));
        wait_until(|| sim.state().buttons_abs == 0);
        // el siguiente clic ya va por el relativo
        s.send(Cmd::Button { name: "right", down: true, rel: false });
        wait_until(|| sim.state().buttons_rel == 2);
        assert_eq!(sim.state().buttons_abs, 0);
        // cambiar a lo mismo no toca nada
        s.send(Cmd::SetOpts(SessionOpts { abs_buttons_via_rel: true }));
        s.send(Cmd::Key { usage: 0x04, down: true });
        wait_until(|| sim.state().keys.contains(&4));
        assert_eq!(sim.state().buttons_rel, 2);
    }

    /// Sin enlace la orden no se pierde: al conectar se usa el camino pedido.
    #[test]
    fn set_opts_while_disconnected_applies_on_connect() {
        use crate::transport::ble::BleOptions;
        let (t, sim, _link) = crate::transport::select::ble_sim(BleOptions::default());
        let slot = Arc::new(Mutex::new(Some(t)));
        let ready = Arc::new(AtomicBool::new(false));
        let r2 = ready.clone();
        let s = Session::spawn_with(
            Box::new(move || {
                if !r2.load(Ordering::Relaxed) {
                    return Err(Error::DeviceNotFound("aún no".into()));
                }
                slot.lock().unwrap().take().map(|t| Box::new(t) as Box<dyn Transport>).ok_or(Error::DeviceNotFound("consumido".into()))
            }),
            "us",
            None,
            SessionOpts { abs_buttons_via_rel: true },
        )
        .unwrap();
        s.send(Cmd::SetOpts(TargetOs::Macos.opts()));
        std::thread::sleep(Duration::from_millis(50));
        ready.store(true, Ordering::Relaxed);
        wait_link(&s);
        s.send(Cmd::Button { name: "left", down: true, rel: false });
        wait_until(|| sim.state().buttons_abs == 1);
        assert_eq!(sim.state().buttons_rel, 0);
    }

    // ---------- propietarios y cifrado (BLE proto 2) de punta a punta: sesión -> transporte -> dongle simulado ----------

    use crate::ble_v1::sim::Sim;
    use crate::dongles::Store;
    use crate::transport::ble::{mockble::MockDongle, BleCtl, BleOptions, BleTransport};
    use crate::transport::SecInfo;

    fn sec_rig(sim: &Sim, ctl: Arc<BleCtl>) -> (Session, MockDongle) {
        let link = crate::transport::select::sim_link(sim);
        let opts = BleOptions { ctl, backoff: vec![Duration::from_millis(5), Duration::from_millis(20)], ..BleOptions::default() };
        let t = BleTransport::spawn(link.connector(), Box::new(crate::ble_v1::BleV1::new()), opts);
        let slot = Arc::new(Mutex::new(Some(t)));
        let s = Session::spawn(Box::new(move || slot.lock().unwrap().take().map(|t| Box::new(t) as Box<dyn Transport>).ok_or(Error::DeviceNotFound("consumido".into()))), "es", None).unwrap();
        (s, link)
    }

    /// Espera un evento que cumpla `f` (hasta 20 s) y lo devuelve.
    fn wait_event(s: &Session, what: &str, f: impl Fn(&Event) -> bool) -> Event {
        let t0 = Instant::now();
        loop {
            match s.events.recv_timeout(Duration::from_millis(50)) {
                Ok(e) if f(&e) => return e,
                _ => assert!(t0.elapsed() < Duration::from_secs(20), "no llegó: {what}"),
            }
        }
    }

    fn reconnecting_with(s: &Session, prefix: &str) -> String {
        match wait_event(s, prefix, |e| matches!(e, Event::Link(LinkState::Reconnecting { reason, .. }) if reason.starts_with(prefix))) {
            Event::Link(LinkState::Reconnecting { reason, .. }) => reason,
            _ => unreachable!(),
        }
    }

    #[test]
    fn empareja_y_conecta_cifrado() {
        let sim = Sim::secure();
        let ctl = BleCtl::new(Store::memory().shared());
        ctl.pair("*");
        let (s, link) = sec_rig(&sim, ctl.clone());
        let did = crate::sec::hex(&sim.dongle_id().unwrap());
        assert_eq!(wait_event(&s, "Paired", |e| matches!(e, Event::Paired(_))), Event::Paired(Ok(did.clone())));
        assert!(matches!(wait_event(&s, "Security", |e| matches!(e, Event::Security(_))), Event::Security(SecInfo { secure: true, displaced: false, dongle_id: Some(ref d) }) if *d == did));
        // la clave queda en el almacén y el dongle tiene la misma
        let (cid, key) = {
            let st = ctl.keyring.lock().unwrap();
            (st.client_id, st.key(&sim.dongle_id().unwrap()).expect("clave guardada"))
        };
        assert_eq!(sim.state().sec.unwrap().owners[0].1, key);
        assert_eq!(ctl.prefs().pair, None, "emparejar ya no está pedido");
        // órdenes: llegan al HID y por el aire no viajan en claro
        let n0 = link.writes().len();
        s.send(Cmd::Key { usage: 0x04, down: true });
        wait_until(|| sim.state().keys.contains(&4));
        assert!(link.writes()[n0..].iter().all(|w| !w.windows(3).any(|x| x == [crate::ble_v1::KEY_DOWN, 1, 4])), "KEY_DOWN en claro");
        // propietarios del dongle conectado
        s.send(Cmd::Owners);
        match wait_event(&s, "Owners", |e| matches!(e, Event::Owners(_))) {
            Event::Owners(Ok(l)) => assert!(l.len() == 1 && l[0].client_id == crate::sec::hex(&cid), "{l:?}"),
            e => panic!("{e:?}"),
        }
        // «Liberar este dongle»: el dongle se queda sin propietarios y corta; al volver ya no es nuestro
        s.send(Cmd::ForgetOwner(0xFF));
        reconnecting_with(&s, "[no-propietario]");
        assert!(sim.state().sec.unwrap().owners.is_empty() && sim.adv().unwrap().pairing());
    }

    #[test]
    fn rechaza_un_dongle_ajeno_y_una_clave_que_el_dongle_no_conoce() {
        // ajeno por el anuncio: ni se conecta
        let sim = Sim::secure();
        sim.add_owner([9; 8], [9; 32], "otro");
        let (s, link) = sec_rig(&sim, BleCtl::new(Store::memory().shared()));
        reconnecting_with(&s, "[no-propietario]");
        assert_eq!(link.connects(), 0);
        drop(s);
        // con una clave guardada que el dongle ya no tiene (lo borraron con BOOT 10 s): NOT_OWNER al HELLO
        let ctl = BleCtl::new(Store::memory().shared());
        ctl.keyring.lock().unwrap().add(&sim.dongle_id().unwrap(), "viejo", &[1; 32], None).unwrap();
        let (s, link) = sec_rig(&sim, ctl);
        reconnecting_with(&s, "[no-propietario]");
        assert!(link.connects() >= 1);
        assert!(sim.state().keys.is_empty());
    }

    #[test]
    fn un_bloque_mal_cifrado_corta_y_se_vuelve_a_autenticar() {
        let ctl = BleCtl::new(Store::memory().shared());
        let sim = crate::transport::select::paired_sim(&ctl);
        let (s, link) = sec_rig(&sim, ctl);
        wait_event(&s, "Security", |e| matches!(e, Event::Security(SecInfo { secure: true, .. })));
        wait_link(&s);
        link.notify(&[0x81, 3, 0x35, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0]); // en claro o manipulado: no descifra
        reconnecting_with(&s, "[cifrado]");
        wait_event(&s, "Security de nuevo", |e| matches!(e, Event::Security(SecInfo { secure: true, .. })));
        assert_eq!(link.connects(), 2);
        s.send(Cmd::Key { usage: 0x05, down: true });
        wait_until(|| sim.state().keys.contains(&5));
    }

    #[test]
    fn en_uso_por_otro_no_se_quita_sin_permiso() {
        let ctl = BleCtl::new(Store::memory().shared());
        let sim = crate::transport::select::paired_sim(&ctl);
        // otro propietario (otro equipo) conectado y autenticado
        sim.add_owner([7; 8], [7; 32], "otro equipo");
        let other = sim.connect();
        sim.authenticate(other, [7; 8], Some([7; 32]), None).unwrap();
        let (s, link) = sec_rig(&sim, ctl.clone());
        reconnecting_with(&s, "[ocupado]");
        assert_eq!(link.connects(), 0);
        // la persona acepta quitárselo (GUI: «¿quitárselo?»)
        ctl.connect_to(&crate::sec::hex(&sim.dongle_id().unwrap()), true);
        assert!(matches!(wait_event(&s, "Security", |e| matches!(e, Event::Security(_))), Event::Security(SecInfo { secure: true, displaced: true, .. })));
        assert_eq!(sim.take_cut(other).as_deref(), Some("desplazado por otro propietario"));
    }

    #[test]
    fn firmware_antiguo_va_en_claro_con_aviso() {
        let (t, sim, _link) = crate::transport::select::ble_sim(BleOptions::default());
        assert_eq!(t.security(), Some(SecInfo { dongle_id: None, secure: false, displaced: false }));
        let slot = Arc::new(Mutex::new(Some(t)));
        let s = Session::spawn(Box::new(move || slot.lock().unwrap().take().map(|t| Box::new(t) as Box<dyn Transport>).ok_or(Error::DeviceNotFound("consumido".into()))), "es", None).unwrap();
        assert_eq!(wait_event(&s, "Security", |e| matches!(e, Event::Security(_))), Event::Security(SecInfo::default()));
        s.send(Cmd::Key { usage: 0x06, down: true });
        wait_until(|| sim.state().keys.contains(&6));
    }
}
