//! Transporte BLE detrás del trait `Transport`.
//!
//! Un hilo (`riotkvm-ble`) es dueño del enlace: escanea por UUID de servicio, conecta, escribe CMD
//! sin respuesta (agrupando varias tramas por escritura hasta la MTU) y recibe EVT. Si el enlace cae se
//! reconecta solo con espera corta (100 ms, 200, 400, 800, 1 s...), como un ratón Bluetooth.
//! El formato de trama lo pone el `Codec` (protocolo "BLE v1" de docs/PROTOCOL.md): este módulo no lo conoce.

pub mod gatt;
pub mod mockble;
#[cfg(feature = "ble")]
pub mod native;
pub mod remember;

pub use gatt::*;

use super::{Confirm, LinkState, SecInfo, TEvent, Trace, Transport};
use crate::dongles::{Keyring, Prefs, Store};
use crate::error::{Error, Result};
use crate::sec;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Escanea dispositivos BLE (`all`: todo lo que anuncie; si no, solo el servicio del dongle).
#[cfg(feature = "ble")]
pub fn scan_devices(window: Duration, all: bool) -> Result<Vec<Seen>> {
    native::scan(window, all)
}
#[cfg(not(feature = "ble"))]
pub fn scan_devices(_window: Duration, _all: bool) -> Result<Vec<Seen>> {
    Err(Error::Usage("este binario se compiló sin soporte BLE (feature `ble`)".into()))
}

/// Qué hacer con una orden codificada.
pub enum Action {
    /// Registros a escribir en CMD (cada elemento es un registro entero: se pueden agrupar).
    Frames(Vec<Vec<u8>>),
    /// Leer la característica INFO (la respuesta sale de `Codec::info_text`).
    ReadInfo,
}

/// Orden codificada.
pub struct Encoded {
    pub action: Action,
    /// La orden espera una respuesta por EVT (status...). Con `ReadInfo` la respuesta es la lectura.
    pub reply: bool,
}

/// Lo que el codec extrae de una notificación EVT.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    /// Respuesta a la orden pendiente más antigua que espera respuesta, ya en el formato de texto del CDC
    /// (`host=1 leds=0x00 ...`, `ok`, `err ...`) para reutilizar el análisis de alto nivel.
    Reply(String),
    /// Estado empujado por el dongle sin que se pida.
    Status(String),
    Pong { seq: u32 },
    /// Respuesta a la barrera: el PC ha recogido todo lo anterior (`err` = no lo ha hecho a tiempo).
    Synced { seq: u32, err: Option<String> },
    /// Error asíncrono notificado por el dongle (se devuelve en el siguiente `flush`).
    Err(String),
}

/// Formato de trama (BLE v1). Lo implementa `riotkvm_core::ble_v1` cuando exista la especificación.
pub trait Codec: Send {
    fn name(&self) -> &str;
    /// Orden de alto nivel (línea del protocolo de texto) -> trama.
    fn encode(&mut self, line: &str) -> Result<Encoded>;
    fn decode(&mut self, evt: &[u8]) -> Vec<Decoded>;
    /// Trama de ping con secuencia (`None` si el protocolo no tiene ping).
    fn ping(&mut self, seq: u32) -> Option<Vec<u8>>;
    /// Trama de barrera (`None` = el protocolo no tiene; se usa el ping).
    fn sync(&mut self, _seq: u32) -> Option<Vec<u8>> {
        None
    }
    /// ¿El INFO dice que el firmware admite la barrera?
    fn info_has_sync(&self, _bytes: &[u8]) -> bool {
        false
    }
    /// Informes USB que produce un registro de teclado o botones (0 = movimiento u órdenes sin informe).
    fn reports(&self, _record: &[u8]) -> usize {
        0
    }
    /// ¿Se pueden concatenar varias tramas en una escritura? (agrupación hasta la MTU)
    fn concat_ok(&self) -> bool {
        false
    }
    /// Fusiona dos registros consecutivos (movimiento de ratón) en uno; `None` si no se pueden fusionar.
    fn merge(&self, _prev: &[u8], _next: &[u8]) -> Option<Vec<u8>> {
        None
    }
    /// Comprueba el INFO leído al conectar (versión de protocolo...). `Err` = no usar este dongle.
    fn check_info(&self, _bytes: &[u8]) -> Result<()> {
        Ok(())
    }
    /// Nombre del dongle según INFO (el que tiene ahora, aunque el sistema tenga cacheado otro). `None` = no lo publica.
    fn info_name(&self, _bytes: &[u8]) -> Option<String> {
        None
    }
    /// `(dongle_id, sec_flags)` si el firmware tiene propietarios y cifrado (CAP_SEC). `None` = en claro.
    fn info_sec(&self, _bytes: &[u8]) -> Option<(sec::Id, u8)> {
        None
    }
    /// INFO crudo -> texto legible.
    fn info_text(&self, bytes: &[u8]) -> String {
        format!("{bytes:02x?}")
    }
}

/// Codec de relleno mientras no exista la especificación: no inventa tramas.
pub struct PendingSpec;
impl Codec for PendingSpec {
    fn name(&self) -> &str {
        "pendiente"
    }
    fn encode(&mut self, _line: &str) -> Result<Encoded> {
        Err(Error::Transport("el protocolo BLE v1 aún no está especificado (docs/PROTOCOL.md): no hay codificador".into()))
    }
    fn decode(&mut self, _evt: &[u8]) -> Vec<Decoded> {
        Vec::new()
    }
    fn ping(&mut self, _seq: u32) -> Option<Vec<u8>> {
        None
    }
}

/// Qué dongle quiere el cliente y con qué claves: lo comparten el hilo BLE y la interfaz (pestaña Dongles).
pub struct BleCtl {
    pub keyring: Keyring,
    prefs: Mutex<Prefs>,
    /// Sube al cambiar de dongle o pedir emparejar: el hilo BLE suelta el enlace y vuelve a elegir.
    gen: AtomicU64,
    /// Nombre de este equipo para PAIR.
    pub host_name: String,
    /// `dongle_id` del enlace autenticado actual.
    connected: Mutex<Option<sec::Id>>,
}

impl std::fmt::Debug for BleCtl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BleCtl {{ prefs: {:?} }}", self.prefs())
    }
}

impl BleCtl {
    pub fn new(keyring: Keyring) -> Arc<BleCtl> {
        BleCtl::named(keyring, &sec::host_name(crate::config::env("HOST_NAME").as_deref()))
    }
    /// Con un nombre de equipo concreto para PAIR (`riotkvm pair --name`).
    pub fn named(keyring: Keyring, host_name: &str) -> Arc<BleCtl> {
        Arc::new(BleCtl { keyring, prefs: Mutex::new(Prefs::default()), gen: AtomicU64::new(0), host_name: sec::host_name(Some(host_name)), connected: Mutex::new(None) })
    }
    /// El almacén del directorio de estado.
    pub fn from_state_dir() -> Arc<BleCtl> {
        BleCtl::new(Store::open().shared())
    }
    pub fn prefs(&self) -> Prefs {
        self.prefs.lock().unwrap().clone()
    }
    /// Cambia lo que se quiere; si cambia, el enlace actual se suelta y se vuelve a elegir.
    pub fn set_prefs(&self, p: Prefs) {
        let mut g = self.prefs.lock().unwrap();
        if *g != p {
            *g = p;
            self.gen.fetch_add(1, Ordering::SeqCst);
        }
    }
    /// Conectar a un dongle concreto (`take`: quitárselo a otro propietario).
    pub fn connect_to(&self, dongle_id: &str, take: bool) {
        self.set_prefs(Prefs { target: Some(dongle_id.to_ascii_lowercase()), take, pair: None });
    }
    /// Emparejar un dongle (o el que esté en emparejamiento, `*`) y quedarse con él.
    pub fn pair(&self, dongle_id: &str) {
        self.set_prefs(Prefs { target: None, take: true, pair: Some(dongle_id.to_ascii_lowercase()) });
    }
    /// Volver al modo automático (propios, el recordado primero).
    pub fn auto(&self) {
        self.set_prefs(Prefs::default());
    }
    /// Suelta el enlace y vuelve a elegir con lo mismo.
    pub fn kick(&self) {
        self.gen.fetch_add(1, Ordering::SeqCst);
    }
    fn generation(&self) -> u64 {
        self.gen.load(Ordering::SeqCst)
    }
    /// `dongle_id` del enlace autenticado actual.
    pub fn connected(&self) -> Option<sec::Id> {
        *self.connected.lock().unwrap()
    }
    /// Tras emparejar: deja de pedirlo y se queda con ese dongle (sin cortar el enlace recién autenticado).
    fn paired(&self, dongle_id: &sec::Id) {
        *self.prefs.lock().unwrap() = Prefs { target: Some(sec::hex(dongle_id)), take: false, pair: None };
    }
    fn pair_failed(&self) {
        let mut g = self.prefs.lock().unwrap();
        g.pair = None;
        g.take = false;
    }
}

#[derive(Debug, Clone)]
pub struct BleOptions {
    /// Esperas entre intentos de reconexión.
    pub backoff: Vec<Duration>,
    /// Plazo de `open()` bloqueante (CLI). 0 = no bloquea (GUI).
    pub open_timeout: Duration,
    pub reply_timeout: Duration,
    /// Hueco mínimo entre escrituras de movimiento puro (~medio intervalo BLE). `RIOTKVM_BLE_MOVE_GAP_US` lo cambia.
    pub move_gap: Duration,
    /// Qué dongle y con qué claves (por defecto: almacén en memoria, vacío; los binarios usan el del directorio de estado).
    pub ctl: Arc<BleCtl>,
}

impl Default for BleOptions {
    fn default() -> Self {
        BleOptions {
            backoff: [100, 200, 400, 800, 1000].iter().map(|m| Duration::from_millis(*m)).collect(),
            open_timeout: Duration::ZERO,
            reply_timeout: Duration::from_secs(2),
            move_gap: Duration::from_micros(crate::config::env("BLE_MOVE_GAP_US").and_then(|v| v.parse().ok()).unwrap_or(7000)),
            ctl: BleCtl::new(Store::memory().shared()),
        }
    }
}

/// Informes de teclado/botones por escritura. El firmware anterior a 1.4.0 solo guarda 32 y ejecuta la escritura entera de
/// golpe: una escritura llena (80 teclas) perdía más de la mitad con `err busy`.
pub const MAX_REPORTS_PER_WRITE: usize = 14;
/// Tiempo que se deja al PC para recoger cada informe (USB: uno por ms) antes de la siguiente escritura con teclas.
const REPORT_TIME: Duration = Duration::from_micros(1200);
/// Firmware sin barrera: tras el pong aún pueden quedar en su cola hasta 32 informes, y soltar o desconectar los borra.
const OLD_FW_DRAIN: Duration = Duration::from_millis(40);

struct Shared {
    state: Mutex<LinkState>,
    /// Primer error diferido de envíos sin espera (se devuelve en `flush`).
    pending_err: Mutex<Option<Error>>,
    events: Mutex<VecDeque<TEvent>>,
    trace: Arc<Trace>,
    security: Mutex<Option<SecInfo>>,
    /// Aviso a la sesión de que hay eventos o un error (ver `Transport::set_waker`).
    waker: Mutex<Option<super::Waker>>,
}

impl Shared {
    fn wake(&self) {
        if let Some(w) = self.waker.lock().unwrap().as_ref() {
            w();
        }
    }
}

pub struct BleTransport {
    /// Algo de lo enviado aún no se ha confirmado.
    unconfirmed: bool,
    last_confirm: Confirm,
    tx: Sender<Inbox>,
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
    opts: BleOptions,
}

impl BleTransport {
    /// Arranca el hilo del enlace (no bloquea; el estado inicial es `Searching`).
    pub fn spawn(connector: Box<dyn GattConnector>, codec: Box<dyn Codec>, opts: BleOptions) -> BleTransport {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared {
            state: Mutex::new(LinkState::Searching),
            pending_err: Mutex::new(None),
            events: Mutex::new(VecDeque::new()),
            trace: Arc::new(Trace::new(Trace::CAP)),
            security: Mutex::new(None),
            waker: Mutex::new(None),
        });
        let (sh, o, tx2) = (shared.clone(), opts.clone(), tx.clone());
        let join = std::thread::Builder::new()
            .name("riotkvm-ble".into())
            .spawn(move || link_thread(connector, codec, o, rx, tx2, sh))
            .expect("hilo BLE");
        BleTransport { unconfirmed: false, last_confirm: Confirm::Dongle, tx, shared, join: Some(join), opts }
    }

    /// Como `spawn`, pero espera a que haya enlace (CLI) o devuelve `DeviceNotFound` al vencer `timeout`.
    pub fn open(connector: Box<dyn GattConnector>, codec: Box<dyn Codec>, opts: BleOptions, timeout: Duration) -> Result<BleTransport> {
        let mut t = BleTransport::spawn(connector, codec, opts);
        let start = Instant::now();
        loop {
            match t.link_state() {
                Some(LinkState::Connected { .. }) => return Ok(t),
                // no es tuyo, en uso por otro, sin emparejar...: esperar no lo arregla
                Some(LinkState::Reconnecting { reason, .. }) if fatal(&reason) => {
                    let _ = t.close();
                    return Err(if reason.starts_with("[ocupado]") || reason.starts_with("[no-propietario]") || reason.starts_with("[para-emparejar]") { Error::DeviceNotFound(reason) } else { Error::Device(reason) });
                }
                other => {
                    if start.elapsed() >= timeout {
                        let why = other.map(|s| s.describe()).unwrap_or_default();
                        let _ = t.close();
                        return Err(Error::DeviceNotFound(format!(
                            "no se pudo conectar con el dongle por BLE en {:.0} s ({why}); ¿está cerca y con luz?",
                            timeout.as_secs_f64()
                        )));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn down(&self) -> Error {
        Error::Transport(format!("sin enlace BLE ({})", self.shared.state.lock().unwrap().describe()))
    }

    /// El control de dongle/claves con el que se abrió.
    pub fn ctl(&self) -> Arc<BleCtl> {
        self.opts.ctl.clone()
    }
}

/// Motivo de fallo que no se arregla reintentando (ver `sec::MSG_*`).
fn fatal(reason: &str) -> bool {
    ["[ocupado]", "[no-propietario]", "[para-emparejar]", "[no-emparejando]", "[lleno]", "[autenticación]"].iter().any(|p| reason.starts_with(p))
}

/// Enlace cifrado: cada escritura CMD y cada notificación EVT es un bloque AES-CCM.
struct SecureLink {
    inner: Box<dyn GattLink>,
    tx: sec::Cipher,
    rx: sec::Cipher,
}

impl GattLink for SecureLink {
    fn id(&self) -> String {
        self.inner.id()
    }
    fn name(&self) -> String {
        self.inner.name()
    }
    fn mtu(&self) -> usize {
        self.inner.mtu()
    }
    fn max_write(&self) -> usize {
        self.inner.max_write().saturating_sub(sec::TAG_LEN)
    }
    fn write_cmd(&mut self, data: &[u8]) -> Result<()> {
        let b = self.tx.seal(data);
        self.inner.write_cmd(&b)
    }
    fn read_info(&mut self) -> Result<Vec<u8>> {
        self.inner.read_info()
    }
    fn disconnect(&mut self) {
        self.inner.disconnect()
    }
    fn open_evt(&mut self, evt: Vec<u8>) -> Result<Vec<u8>> {
        self.rx.open(&evt).ok_or_else(|| Error::Transport(sec::MSG_BAD_BLOCK.into()))
    }
}

/// Escribe registros en claro agrupados en escrituras que quepan.
fn write_records(link: &mut dyn GattLink, recs: &[Vec<u8>]) -> Result<()> {
    let max = link.max_write();
    let mut buf: Vec<u8> = Vec::new();
    for r in recs {
        if !buf.is_empty() && buf.len() + r.len() > max {
            link.write_cmd(&buf)?;
            buf.clear();
        }
        buf.extend_from_slice(r);
    }
    if !buf.is_empty() {
        link.write_cmd(&buf)?;
    }
    Ok(())
}

/// MTU mínima para que quepan los EVT STATS cifrados (19 B + 8 de tag + 3 de ATT).
pub const MIN_MTU_STATS: usize = 30;

/// Plazo del apretón de manos (el dongle corta a los 5 s).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Empareja (si se pide) y autentica. `Err(None)` = se pidió cerrar el transporte.
fn handshake(link: &mut dyn GattLink, rx: &Receiver<Inbox>, carry: &mut VecDeque<Inbox>, ctl: &BleCtl, did: sec::Id, dongle_name: &str, sh: &Shared) -> std::result::Result<sec::Authed, Option<Error>> {
    let (key, cid) = {
        let mut st = ctl.keyring.lock().unwrap();
        st.reload(); // otro proceso (la CLI) pudo emparejar u olvidar
        (st.key(&did), st.client_id)
    };
    let want_pair = ctl.prefs().pair.is_some_and(|p| p == "*" || p == sec::hex(&did));
    let (mut hs, first) = sec::Handshake::start(did, cid, key, want_pair.then_some(ctl.host_name.as_str())).map_err(Some)?;
    write_records(link, &first).map_err(Some)?;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Some(Error::Device(sec::MSG_TIMEOUT.into())));
        }
        match rx.recv_timeout(left) {
            Ok(Inbox::Evt(b)) => match hs.on_evt(&b).map_err(Some)? {
                sec::Step::Send(r) => write_records(link, &r).map_err(Some)?,
                sec::Step::Wait => {}
                sec::Step::Done(a) => {
                    if let Some(k) = a.paired {
                        let r = ctl.keyring.lock().unwrap().add(&did, dongle_name, &k, Some(&link.id()));
                        ctl.paired(&did);
                        push_event(sh, TEvent::Paired(r.map(|_| sec::hex(&did)).map_err(|e| e.message().to_string())));
                    } else {
                        ctl.keyring.lock().unwrap().seen_as(&did, &link.id());
                    }
                    return Ok(*a);
                }
            },
            Ok(Inbox::Lost(r)) => return Err(Some(Error::Transport(r))),
            Ok(Inbox::Close) => return Err(None),
            Ok(m) => carry.push_back(m),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(None),
        }
    }
}

impl Transport for BleTransport {
    fn name(&self) -> &str {
        "ble"
    }

    fn send(&mut self, line: &str, wait: bool) -> Result<Option<String>> {
        self.unconfirmed |= !matches!(line.split(' ').next(), Some("status" | "info"));
        if !self.shared.state.lock().unwrap().is_connected() {
            let e = self.down();
            if wait {
                return Err(e);
            }
            self.shared.pending_err.lock().unwrap().get_or_insert(e);
            return Ok(None);
        }
        if wait {
            let (r, rx) = channel();
            self.tx.send(Inbox::Out { line: line.to_string(), reply: Some(r), t: Instant::now() }).map_err(|_| Error::Transport("hilo BLE terminado".into()))?;
            match rx.recv_timeout(self.opts.reply_timeout + Duration::from_secs(1)) {
                Ok(r) => r.map(Some),
                Err(_) => Err(Error::Transport(format!("sin respuesta BLE a {:?}", line))),
            }
        } else {
            self.tx.send(Inbox::Out { line: line.to_string(), reply: None, t: Instant::now() }).map_err(|_| Error::Transport("hilo BLE terminado".into()))?;
            Ok(None)
        }
    }

    fn flush(&mut self) -> Result<()> {
        if self.shared.state.lock().unwrap().is_connected() {
            let (r, rx) = channel();
            if self.tx.send(Inbox::Flush(r)).is_ok() {
                if let Ok(res) = rx.recv_timeout(Duration::from_secs(2)) {
                    res?;
                }
            }
        }
        match self.shared.pending_err.lock().unwrap().take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn confirm(&mut self) -> Result<Confirm> {
        if !self.unconfirmed {
            self.flush()?;
            return Ok(self.last_confirm);
        }
        self.unconfirmed = false;
        if !self.shared.state.lock().unwrap().is_connected() {
            return Err(self.shared.pending_err.lock().unwrap().take().unwrap_or_else(|| self.down()));
        }
        let (r, rx) = channel();
        self.tx.send(Inbox::Sync(r)).map_err(|_| Error::Transport("hilo BLE terminado".into()))?;
        let res = rx.recv_timeout(self.opts.reply_timeout + Duration::from_secs(2)).unwrap_or_else(|_| Err(Error::Transport("el dongle no confirma lo enviado (sin respuesta BLE)".into())));
        // un ERR concreto (busy, sin host...) dice más que el fallo de la barrera
        if let Some(e) = self.shared.pending_err.lock().unwrap().take() {
            return Err(e);
        }
        self.last_confirm = res?;
        if self.last_confirm == Confirm::Dongle {
            std::thread::sleep(OLD_FW_DRAIN);
        }
        Ok(self.last_confirm)
    }

    fn trace(&self) -> Option<Arc<Trace>> {
        Some(self.shared.trace.clone())
    }

    fn poll_error(&mut self) -> Result<()> {
        match self.shared.pending_err.lock().unwrap().take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn close(&mut self) -> Result<()> {
        let _ = self.tx.send(Inbox::Close);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        Ok(())
    }

    fn poll_events(&mut self) -> Vec<TEvent> {
        self.shared.events.lock().unwrap().drain(..).collect()
    }

    fn self_healing(&self) -> bool {
        true
    }

    fn set_waker(&mut self, w: super::Waker) -> bool {
        *self.shared.waker.lock().unwrap() = Some(w);
        true
    }

    fn link_state(&self) -> Option<LinkState> {
        Some(self.shared.state.lock().unwrap().clone())
    }

    fn security(&self) -> Option<SecInfo> {
        self.shared.security.lock().unwrap().clone()
    }

    fn ping(&mut self) -> Result<Duration> {
        if !self.shared.state.lock().unwrap().is_connected() {
            return Err(self.down());
        }
        let (r, rx) = channel();
        self.tx.send(Inbox::Ping(r)).map_err(|_| Error::Transport("hilo BLE terminado".into()))?;
        rx.recv_timeout(self.opts.reply_timeout + Duration::from_secs(1)).map_err(|_| Error::Transport("sin pong BLE".into()))?
    }

    fn ping_nowait(&mut self) -> Result<()> {
        if !self.shared.state.lock().unwrap().is_connected() {
            return Err(self.down());
        }
        // el hilo BLE publica el RTT como evento al llegar el pong; la respuesta por canal se descarta
        let (r, _) = channel();
        self.tx.send(Inbox::Ping(r)).map_err(|_| Error::Transport("hilo BLE terminado".into()))
    }
}

impl Drop for BleTransport {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn set_state(sh: &Shared, s: LinkState) {
    let mut g = sh.state.lock().unwrap();
    if *g != s {
        *g = s.clone();
        drop(g);
        push_event(sh, TEvent::Link(s));
    }
}

/// Lo que se tira porque no hay enlace. Si era entrada, queda anotado: el siguiente `flush`/`confirm` lo dice en vez de
/// dar por bueno un texto que no salió.
fn drop_unsent(sh: &Shared, m: Inbox) {
    let down = || Error::Transport("sin enlace BLE".into());
    match m {
        Inbox::Out { reply: Some(r), .. } => {
            let _ = r.send(Err(down()));
        }
        Inbox::Out { reply: None, .. } => {
            defer_err(sh, Error::Transport("enlace BLE perdido a mitad del envío: parte no ha salido".into()));
        }
        Inbox::Flush(r) => {
            let _ = r.send(Ok(()));
        }
        Inbox::Ping(r) => {
            let _ = r.send(Err(down()));
        }
        Inbox::Sync(r) => {
            let _ = r.send(Err(down()));
        }
        Inbox::Evt(_) | Inbox::Lost(_) | Inbox::Close => {}
    }
}

struct Waiting {
    reply: Sender<Result<String>>,
    since: Instant,
}

/// ¿Movimiento de ratón sin respuesta? (se agrupa y se frena a un envío por `move_gap`)
fn is_motion(m: &Inbox) -> bool {
    matches!(m, Inbox::Out { line, reply: None, .. } if line.starts_with("mm ") || line.starts_with("ma "))
}

/// Cómo acaba el servicio de un enlace.
enum Ended {
    /// Se pidió cerrar el transporte.
    Close,
    /// Enlace perdido (motivo): se reconecta.
    Lost(String),
}

/// Cómo acaba la preparación de un enlace recién conectado.
enum Setup {
    Ready(Box<Conn>),
    Retry,
    Close,
}

/// Hilo del enlace: conectar -> preparar (INFO, apretón de manos) -> servir -> (perdido) -> esperar -> conectar...
fn link_thread(connector: Box<dyn GattConnector>, codec: Box<dyn Codec>, opts: BleOptions, rx: Receiver<Inbox>, tx: Sender<Inbox>, sh: Arc<Shared>) {
    crate::rt::boost_current_thread();
    let mut lt = LinkThread { connector, codec, opts, rx, tx, sh, attempt: 0, seq: 0 };
    lt.run();
    *lt.opts.ctl.connected.lock().unwrap() = None;
    set_state(&lt.sh, LinkState::Searching);
}

struct LinkThread {
    connector: Box<dyn GattConnector>,
    codec: Box<dyn Codec>,
    opts: BleOptions,
    rx: Receiver<Inbox>,
    tx: Sender<Inbox>,
    sh: Arc<Shared>,
    attempt: u32,
    /// Secuencia de pings y barreras.
    seq: u32,
}

impl LinkThread {
    fn run(&mut self) {
        loop {
            let Some(link) = self.connect() else { return };
            let mut conn = match self.setup(link) {
                Setup::Ready(c) => c,
                Setup::Retry => continue,
                Setup::Close => return,
            };
            match self.serve(&mut conn) {
                Ended::Close => {
                    conn.link.disconnect();
                    return;
                }
                Ended::Lost(why) => self.lost(*conn, why),
            }
        }
    }

    fn reconnecting(&mut self, reason: String) {
        self.attempt += 1;
        set_state(&self.sh, LinkState::Reconnecting { attempt: self.attempt, reason });
    }

    /// Espera sin enlace: lo que llegue se tira (no se acumula entrada vieja). Si `watch_gen`, se corta también al
    /// cambiar de dongle (se mira cada 20 ms). `true` = se pidió cerrar.
    fn idle(&self, dur: Duration, watch_gen: Option<u64>) -> bool {
        let until = Instant::now() + dur;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || watch_gen.is_some_and(|g| self.opts.ctl.generation() != g) {
                return false;
            }
            let step = if watch_gen.is_some() { left.min(Duration::from_millis(20)) } else { left };
            match self.rx.recv_timeout(step) {
                Ok(Inbox::Close) | Err(RecvTimeoutError::Disconnected) => return true,
                Ok(m) => drop_unsent(&self.sh, m),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Conecta (con espera creciente entre intentos). `None` = se pidió cerrar.
    fn connect(&mut self) -> Option<Box<dyn GattLink>> {
        loop {
            // atender órdenes de cierre mientras no hay enlace; el resto se descarta
            loop {
                match self.rx.try_recv() {
                    Ok(Inbox::Close) => return None,
                    Ok(m) => drop_unsent(&self.sh, m),
                    Err(_) => break,
                }
            }
            let sh = &self.sh;
            let mut status = |s: LinkState| set_state(sh, s);
            match self.connector.connect(self.tx.clone(), &mut status, &self.opts.ctl) {
                Ok(l) => return Some(l),
                Err(e) => {
                    self.reconnecting(e.message().to_string());
                    let b = &self.opts.backoff;
                    let wait = b.get((self.attempt as usize - 1).min(b.len().saturating_sub(1))).copied().unwrap_or(Duration::from_secs(1));
                    if self.idle(wait, None) {
                        return None;
                    }
                }
            }
        }
    }

    /// Enlace recién conectado: compatibilidad (INFO), propiedad y apretón de manos.
    fn setup(&mut self, mut link: Box<dyn GattLink>) -> Setup {
        let gen0 = self.opts.ctl.generation();
        let (mut info_name, mut has_sync, mut sec_info) = (None, false, None);
        if let Ok(info) = link.read_info() {
            info_name = self.codec.info_name(&info);
            has_sync = self.codec.info_has_sync(&info);
            sec_info = self.codec.info_sec(&info);
            if let Err(e) = self.codec.check_info(&info) {
                link.disconnect();
                self.reconnecting(e.message().to_string());
                std::thread::sleep(Duration::from_millis(1000));
                return Setup::Retry;
            }
        }
        let name = info_name.unwrap_or_else(|| link.name());
        // un `Lost` de un enlace anterior que quedara en cola no debe tumbar este
        let mut carry: VecDeque<Inbox> = VecDeque::new();
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Inbox::Lost(_) => {}
                Inbox::Close => return Setup::Close,
                // con cifrado, lo que llegó en claro antes de autenticar (STATE al suscribirse...) no vale
                Inbox::Evt(_) if sec_info.is_some() => {}
                m => carry.push_back(m),
            }
        }
        let info = match sec_info {
            None => SecInfo { dongle_id: None, secure: false, displaced: false },
            // el anuncio pudo llegar sin manufacturer data (va en el scan response): INFO también dice si lo usa otro
            Some((_, flags)) if flags & sec::F_IN_USE != 0 && !self.opts.ctl.prefs().take => {
                link.disconnect();
                self.reconnecting(sec::MSG_IN_USE.into());
                return if self.idle(Duration::from_millis(1500), Some(gen0)) { Setup::Close } else { Setup::Retry };
            }
            Some((did, _)) => match handshake(link.as_mut(), &self.rx, &mut carry, &self.opts.ctl, did, &name, &self.sh) {
                Ok(a) => {
                    *self.opts.ctl.connected.lock().unwrap() = Some(did);
                    // quitárselo a otro vale una vez: si luego nos lo quitan, no se recupera solo (sin ping-pong)
                    self.opts.ctl.prefs.lock().unwrap().take = false;
                    link = Box::new(SecureLink { inner: link, tx: a.tx, rx: a.rx });
                    SecInfo { dongle_id: Some(sec::hex(&did)), secure: true, displaced: a.displaced }
                }
                Err(None) => {
                    link.disconnect();
                    return Setup::Close;
                }
                Err(Some(e)) => {
                    link.disconnect();
                    if self.opts.ctl.prefs().pair.is_some() {
                        self.opts.ctl.pair_failed();
                        push_event(&self.sh, TEvent::Paired(Err(e.message().to_string())));
                    }
                    self.reconnecting(e.message().to_string());
                    // no es tuyo, sin respuesta...: sin martillear al dongle (atento a Close y a un cambio de dongle)
                    return if self.idle(Duration::from_millis(1500), Some(gen0)) { Setup::Close } else { Setup::Retry };
                }
            },
        };
        let mtu = link.mtu();
        let secure = info.secure;
        *self.sh.security.lock().unwrap() = Some(info.clone());
        push_event(&self.sh, TEvent::Security(info));
        // el nombre de INFO manda sobre el anunciado: macOS/Windows cachean el nombre GAP de un dispositivo ya visto
        set_state(&self.sh, LinkState::Connected { name, mtu });
        Setup::Ready(Box::new(Conn {
            link,
            gen0,
            has_sync,
            secure,
            mtu,
            carry,
            waiting: VecDeque::new(),
            ping: None,
            sync: None,
            unconfirmed: false,
            keys_ready: Instant::now(),
            last_write: Instant::now() - Duration::from_secs(1),
        }))
    }

    /// Sirve el enlace hasta que se pierde o se pide cerrar.
    fn serve(&mut self, c: &mut Conn) -> Ended {
        loop {
            let first = match c.carry.pop_front() {
                Some(m) => Some(m),
                None => match self.rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return Ended::Close,
                },
            };
            c.expire(&self.opts);
            // otro dongle, emparejar...: se suelta este enlace y se vuelve a elegir
            if self.opts.ctl.generation() != c.gen0 {
                return Ended::Lost("cambio de dongle".into());
            }
            let Some(first) = first else { continue };
            // drenar todo lo pendiente para agrupar en escrituras
            let mut batch = vec![first];
            batch.extend(c.carry.drain(..));
            batch.extend(self.rx.try_iter());
            if batch.iter().all(is_motion) {
                self.wait_motion_gap(c, &mut batch);
            }
            let mut out = Batch { buf: WriteBuf::default(), flushes: Vec::new() };
            let mut items = batch.into_iter();
            let r = items.try_for_each(|m| self.handle(c, &mut out, m)).and_then(|_| c.write(&mut out.buf, &self.sh).map_err(Some));
            for f in out.flushes {
                let _ = f.send(Ok(()));
            }
            match r {
                Ok(()) => {}
                Err(None) => return Ended::Close,
                Err(Some(lost)) => {
                    // lo que quedaba en el lote o en el búfer no ha salido
                    if !out.buf.buf.is_empty() {
                        drop_unsent(&self.sh, Inbox::Out { line: String::new(), reply: None, t: Instant::now() });
                    }
                    for m in items {
                        drop_unsent(&self.sh, m);
                    }
                    return Ended::Lost(lost);
                }
            }
        }
    }

    /// Movimiento puro: no se escribe más de una vez por `move_gap` (~medio intervalo BLE). Mientras se espera se sigue
    /// fusionando (último destino / suma de deltas): menos paquetes y nada de cola en la pila. Una tecla, un botón o un
    /// ping que llegue corta la espera y sale ya.
    fn wait_motion_gap(&self, c: &Conn, batch: &mut Vec<Inbox>) {
        let until = c.last_write + self.opts.move_gap;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            let Ok(m) = self.rx.recv_timeout(left) else { return };
            let motion = is_motion(&m);
            batch.push(m);
            if !motion {
                return;
            }
        }
    }

    /// Una entrada del lote. `Err(None)` = cerrar; `Err(Some(motivo))` = enlace perdido.
    fn handle(&mut self, c: &mut Conn, out: &mut Batch, m: Inbox) -> std::result::Result<(), Option<String>> {
        let lost = |e: Error| Some(e.message().to_string());
        match m {
            Inbox::Close => {
                let _ = c.write(&mut out.buf, &self.sh); // lo ya agrupado sale antes de cerrar
                return Err(None);
            }
            Inbox::Lost(r) => return Err(Some(r)),
            Inbox::Evt(bytes) => {
                let bytes = c.link.open_evt(bytes).map_err(lost)?;
                for d in self.codec.decode(&bytes) {
                    c.decoded(d, &self.sh);
                }
            }
            Inbox::Flush(r) => out.flushes.push(r),
            Inbox::Sync(r) => {
                self.seq = (self.seq + 1) & 0xFFFF;
                let frame = if c.has_sync { self.codec.sync(self.seq) } else { None }.or_else(|| self.codec.ping(self.seq));
                c.write(&mut out.buf, &self.sh).map_err(Some)?;
                match frame {
                    Some(f) => {
                        c.sync = Some((self.seq, Instant::now(), r));
                        c.link.write_cmd(&f).map_err(lost)?;
                    }
                    None => drop(r.send(Ok(Confirm::Dongle))),
                }
            }
            Inbox::Ping(r) => {
                self.seq = (self.seq + 1) & 0xFFFF;
                match self.codec.ping(self.seq) {
                    Some(frame) => {
                        c.write(&mut out.buf, &self.sh).map_err(Some)?;
                        c.ping = Some((self.seq, Instant::now(), r));
                        c.link.write_cmd(&frame).map_err(lost)?;
                    }
                    None => drop(r.send(Err(Error::Transport("el protocolo BLE no tiene ping".into())))),
                }
            }
            // cifrado con MTU < 30: el firmware descarta los EVT STATS (19 B + tag no caben)
            Inbox::Out { line, reply, .. } if c.secure && c.mtu < MIN_MTU_STATS && line.starts_with("stats") => {
                let e = Error::Device(format!("con el enlace cifrado y MTU {} los contadores no caben en una notificación (hace falta MTU 30 o más): usa -p COMx con el dongle enchufado a este equipo", c.mtu));
                reply_or_defer(&self.sh, reply, Err(e));
            }
            Inbox::Out { line, reply, t } => match self.codec.encode(&line) {
                Err(e) => reply_or_defer(&self.sh, reply, Err(e)),
                Ok(Encoded { action: Action::ReadInfo, .. }) => {
                    c.write(&mut out.buf, &self.sh).map_err(Some)?;
                    match c.link.read_info() {
                        Ok(b) => {
                            if let Some(r) = reply {
                                let _ = r.send(Ok(self.codec.info_text(&b)));
                            }
                        }
                        Err(e) => {
                            if let Some(r) = reply {
                                let _ = r.send(Err(e.clone()));
                            }
                            return Err(lost(e));
                        }
                    }
                }
                // las órdenes con respuesta salen solas, en orden
                Ok(Encoded { action: Action::Frames(frames), reply: true }) => {
                    c.write(&mut out.buf, &self.sh).map_err(Some)?;
                    if let Some(r) = reply {
                        c.waiting.push_back(Waiting { reply: r, since: Instant::now() });
                    }
                    let max = c.link.max_write();
                    for f in frames {
                        if f.len() > max {
                            defer_err(&self.sh, too_big(f.len(), max));
                            continue;
                        }
                        c.link.write_cmd(&f).map_err(lost)?;
                    }
                }
                Ok(Encoded { action: Action::Frames(frames), reply: false }) => {
                    if let Some(r) = reply {
                        let _ = r.send(Ok("ok".into()));
                    }
                    let max = c.link.max_write();
                    for f in frames {
                        if f.len() > max {
                            defer_err(&self.sh, too_big(f.len(), max));
                            continue;
                        }
                        if !self.codec.concat_ok() {
                            c.write(&mut out.buf, &self.sh).map_err(Some)?;
                            c.link.write_cmd(&f).map_err(lost)?;
                            continue;
                        }
                        let wb = &mut out.buf;
                        // fusión de movimiento con el registro anterior de la misma escritura
                        if wb.buf.len() > wb.last_start {
                            if let Some(m) = self.codec.merge(&wb.buf[wb.last_start..], &f) {
                                wb.buf.truncate(wb.last_start);
                                wb.buf.extend_from_slice(&m);
                                continue;
                            }
                        }
                        let n = self.codec.reports(&f);
                        if wb.buf.len() + f.len() > max || (n > 0 && wb.reports + n > MAX_REPORTS_PER_WRITE) {
                            c.write(wb, &self.sh).map_err(Some)?;
                        }
                        wb.push(&f, n, &line, t);
                    }
                }
            },
        }
        Ok(())
    }

    /// Enlace perdido: se avisa a quien esperaba y se reconecta ya.
    fn lost(&mut self, mut c: Conn, lost: String) {
        for w in c.waiting.drain(..) {
            let _ = w.reply.send(Err(Error::Transport(format!("enlace BLE perdido: {lost}"))));
        }
        if let Some(p) = c.ping.take() {
            let _ = p.2.send(Err(Error::Transport("enlace BLE perdido".into())));
        }
        if let Some(p) = c.sync.take() {
            let _ = p.2.send(Err(Error::Transport(format!("enlace BLE perdido antes de confirmar lo enviado: {lost}"))));
        } else if c.unconfirmed {
            defer_err(&self.sh, Error::Transport(format!("enlace BLE perdido sin confirmar lo último enviado: {lost}")));
        }
        c.link.disconnect();
        *self.opts.ctl.connected.lock().unwrap() = None;
        *self.sh.security.lock().unwrap() = None;
        self.attempt = 1;
        set_state(&self.sh, LinkState::Reconnecting { attempt: self.attempt, reason: lost });
    }
}

/// Un enlace servido y lo que tiene en vuelo.
struct Conn {
    link: Box<dyn GattLink>,
    /// Generación de `BleCtl` con la que se conectó (si cambia, se suelta).
    gen0: u64,
    /// El firmware tiene barrera (1.4.0+).
    has_sync: bool,
    secure: bool,
    mtu: usize,
    /// Lo que llegó durante el apretón de manos.
    carry: VecDeque<Inbox>,
    waiting: VecDeque<Waiting>,
    ping: Option<(u32, Instant, Sender<Result<Duration>>)>,
    sync: Option<(u32, Instant, Sender<Result<Confirm>>)>,
    /// Hay entrada escrita que ninguna barrera ha confirmado.
    unconfirmed: bool,
    /// Cuándo habrá recogido el PC las teclas ya escritas.
    keys_ready: Instant,
    last_write: Instant,
}

impl Conn {
    /// Caducan respuestas, pings y barreras sin contestar.
    fn expire(&mut self, opts: &BleOptions) {
        while self.waiting.front().is_some_and(|w| w.since.elapsed() > opts.reply_timeout) {
            let w = self.waiting.pop_front().unwrap();
            let _ = w.reply.send(Err(Error::Transport("sin respuesta del dongle (timeout BLE)".into())));
        }
        if self.ping.as_ref().is_some_and(|p| p.1.elapsed() > opts.reply_timeout) {
            let p = self.ping.take().unwrap();
            let _ = p.2.send(Err(Error::Transport("sin pong (timeout BLE)".into())));
        }
        if self.sync.as_ref().is_some_and(|p| p.1.elapsed() > opts.reply_timeout + Duration::from_secs(1)) {
            let p = self.sync.take().unwrap();
            let _ = p.2.send(Err(Error::Transport("el dongle no confirma lo enviado (timeout BLE)".into())));
        }
    }

    /// Lo que dice una notificación EVT ya decodificada.
    fn decoded(&mut self, d: Decoded, sh: &Shared) {
        match d {
            Decoded::Reply(line) => {
                if let Some(w) = self.waiting.pop_front() {
                    let _ = w.reply.send(Ok(line));
                }
            }
            Decoded::Status(line) => push_event(sh, TEvent::StatusLine(line)),
            Decoded::Err(m) => defer_err(sh, Error::Device(m)),
            Decoded::Synced { seq, err } => {
                if self.sync.as_ref().is_some_and(|p| p.0 == seq) {
                    let p = self.sync.take().unwrap();
                    self.unconfirmed = false;
                    let _ = p.2.send(match err {
                        None => Ok(Confirm::Host),
                        Some(m) => Err(Error::Device(m)),
                    });
                }
            }
            Decoded::Pong { seq } if self.sync.as_ref().is_some_and(|p| p.0 == seq) => {
                self.unconfirmed = false;
                let _ = self.sync.take().unwrap().2.send(Ok(Confirm::Dongle));
            }
            Decoded::Pong { seq } => {
                if self.ping.as_ref().is_some_and(|p| p.0 == seq) {
                    let (_, t, r) = self.ping.take().unwrap();
                    let d = t.elapsed();
                    push_event(sh, TEvent::Rtt(d.as_micros() as u64));
                    let _ = r.send(Ok(d));
                }
            }
        }
    }

    /// Escribe lo agrupado (si hay algo). `Err` = motivo del enlace perdido.
    fn write(&mut self, wb: &mut WriteBuf, sh: &Shared) -> std::result::Result<(), String> {
        let r = if wb.buf.is_empty() { Ok(()) } else { self.write_now(wb, sh) };
        wb.t = None;
        wb.last_start = 0;
        r
    }

    fn write_now(&mut self, wb: &mut WriteBuf, sh: &Shared) -> std::result::Result<(), String> {
        if wb.reports > 0 {
            std::thread::sleep(self.keys_ready.saturating_duration_since(Instant::now()));
        }
        let tw = Instant::now();
        self.unconfirmed = true;
        let w = self.link.write_cmd(&wb.buf);
        for (l, t) in wb.lines.drain(..) {
            sh.trace.record(l, t, tw, Instant::now(), w.is_ok());
        }
        w.map_err(|e| e.message().to_string())?;
        // con barrera (1.4.0+) el dongle espera a que haya hueco y nos frena él
        if wb.reports > 0 && !self.has_sync {
            self.keys_ready = Instant::now() + REPORT_TIME * wb.reports as u32;
        }
        wb.reports = 0;
        // el hueco se cuenta desde que EMPIEZA la escritura: con respuesta (macOS, ~28 ms) la llamada ya dura más que el
        // hueco y contarlo desde el final retrasaba cada movimiento otros `move_gap`
        self.last_write = tw;
        crate::latency::record_write(wb.t.take().map(|t| t.elapsed()), tw.elapsed());
        wb.buf.clear();
        Ok(())
    }
}

/// Lo que produce un lote: la escritura en curso y los `flush` a contestar al acabar.
struct Batch {
    buf: WriteBuf,
    flushes: Vec<Sender<Result<()>>>,
}

/// Registros agrupados para una sola escritura CMD.
#[derive(Default)]
struct WriteBuf {
    buf: Vec<u8>,
    /// Dónde empieza el último registro (para fusionar movimiento).
    last_start: usize,
    /// Encolado del registro más antiguo.
    t: Option<Instant>,
    /// Informes USB (teclas y botones) que lleva.
    reports: usize,
    /// Órdenes que lleva, para la traza de latencia.
    lines: Vec<(String, Instant)>,
}

impl WriteBuf {
    fn push(&mut self, f: &[u8], reports: usize, line: &str, t: Instant) {
        self.last_start = self.buf.len();
        self.reports += reports;
        if self.lines.last().map(|l| l.1 != t || l.0 != line).unwrap_or(true) {
            self.lines.push((line.to_string(), t));
        }
        self.t.get_or_insert(t);
        self.buf.extend_from_slice(f);
    }
}

/// Contesta a quien espera o, si no espera, deja el error para el siguiente `flush`.
fn reply_or_defer(sh: &Shared, reply: Option<Sender<Result<String>>>, r: Result<String>) {
    match (reply, r) {
        (Some(tx), r) => drop(tx.send(r)),
        (None, Err(e)) => defer_err(sh, e),
        (None, Ok(_)) => {}
    }
}

/// Primer error diferido (se devuelve en el siguiente `flush`/`poll_error`). Despierta a la sesión.
fn defer_err(sh: &Shared, e: Error) {
    sh.pending_err.lock().unwrap().get_or_insert(e);
    sh.wake();
}

/// Evento para `poll_events`. Despierta a la sesión (no tiene que sondear).
fn push_event(sh: &Shared, e: TEvent) {
    sh.events.lock().unwrap().push_back(e);
    sh.wake();
}

fn too_big(len: usize, max: usize) -> Error {
    Error::Usage(format!("orden de {len} B: no cabe en una escritura de {max} B (MTU del enlace; con MTU 23 y cifrado solo caben 12 B)"))
}

#[cfg(test)]
mod tests {
    use super::mockble::MockDongle;
    use super::*;

    /// Codec de PRUEBA (no es el formato BLE v1): trama = [len, bytes de la línea]. Solo ejercita la maquinaria.
    struct TestCodec;
    impl Codec for TestCodec {
        fn name(&self) -> &str {
            "test"
        }
        fn encode(&mut self, line: &str) -> Result<Encoded> {
            let mut f = vec![line.len() as u8];
            f.extend_from_slice(line.as_bytes());
            Ok(Encoded { action: Action::Frames(vec![f]), reply: line == "status" || line == "info" })
        }
        fn decode(&mut self, evt: &[u8]) -> Vec<Decoded> {
            match evt.first() {
                Some(b'R') => vec![Decoded::Reply(String::from_utf8_lossy(&evt[1..]).into())],
                Some(b'S') => vec![Decoded::Status(String::from_utf8_lossy(&evt[1..]).into())],
                Some(b'P') => vec![Decoded::Pong { seq: u32::from_le_bytes(evt[1..5].try_into().unwrap()) }],
                _ => vec![],
            }
        }
        fn ping(&mut self, seq: u32) -> Option<Vec<u8>> {
            let mut f = vec![b'p'];
            f.extend_from_slice(&seq.to_le_bytes());
            Some(f)
        }
        fn concat_ok(&self) -> bool {
            true
        }
    }

    fn fast() -> BleOptions {
        BleOptions { backoff: vec![Duration::from_millis(5), Duration::from_millis(10)], ..BleOptions::default() }
    }

    fn open(d: &MockDongle) -> BleTransport {
        BleTransport::open(d.connector(), Box::new(TestCodec), fast(), Duration::from_secs(20)).unwrap()
    }

    fn wait(f: impl Fn() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(20), "timeout");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn connects_and_reports_state() {
        let d = MockDongle::new();
        let mut t = open(&d);
        assert!(matches!(t.link_state(), Some(LinkState::Connected { mtu: 247, .. })));
        let evs = t.poll_events();
        assert!(evs.iter().any(|e| matches!(e, TEvent::Link(LinkState::Connected { .. }))));
        assert!(t.self_healing());
    }

    #[test]
    fn open_times_out_when_dongle_absent() {
        let d = MockDongle::new();
        d.fail_next_connects(1000);
        let e = BleTransport::open(d.connector(), Box::new(TestCodec), fast(), Duration::from_millis(150)).err().unwrap();
        assert!(matches!(e, Error::DeviceNotFound(_)), "{e:?}");
        assert_eq!(e.exit_code(), 3);
    }

    #[test]
    fn batches_frames_up_to_mtu() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let d = MockDongle::new();
        d.set_mtu(23); // carga útil 20
        // Determinista: la 1.ª escritura bloquea al hilo BLE dentro del dongle simulado hasta que se han encolado las demás,
        // así que éstas salen necesariamente agrupadas (no depende de la velocidad del hilo de pruebas).
        let entered = Arc::new(AtomicBool::new(false));
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let e2 = entered.clone();
        let first = AtomicBool::new(true);
        d.set_responder(move |_| {
            if first.swap(false, Ordering::SeqCst) {
                e2.store(true, Ordering::SeqCst);
                let _ = gate_rx.lock().unwrap().recv_timeout(Duration::from_secs(20));
            }
            vec![]
        });
        let mut t = open(&d);
        t.send("kd 4", false).unwrap(); // trama de 5 bytes: 1.ª escritura (queda bloqueada)
        wait(|| entered.load(Ordering::SeqCst));
        for _ in 0..9 {
            t.send("kd 4", false).unwrap();
        }
        gate_tx.send(()).unwrap();
        t.flush().unwrap();
        let w = d.writes();
        assert!(w.iter().all(|x| x.len() <= 20), "{w:?}");
        assert_eq!(w.iter().map(|x| x.len()).sum::<usize>(), 50, "no se pierde ninguna trama");
        // 1 escritura suelta + 45 bytes en bloques de 4 tramas (20 B) = 4 escrituras exactas
        assert_eq!(w.len(), 4, "{:?}", w.iter().map(|x| x.len()).collect::<Vec<_>>());
    }

    #[test]
    fn motion_is_throttled_but_keys_go_out_at_once() {
        // hueco de movimiento exagerado (1,5 s): todo lo que se mida es holgadísimo frente al ruido del planificador
        let d = MockDongle::new();
        let opts = BleOptions { move_gap: Duration::from_millis(1500), ..fast() };
        let mut t = BleTransport::open(d.connector(), Box::new(TestCodec), opts, Duration::from_secs(20)).unwrap();
        t.send("mm 1 0", false).unwrap(); // sale ya (no hay escritura reciente)
        wait(|| d.writes().len() == 1);
        for _ in 0..60 {
            t.send("mm 1 0", false).unwrap(); // los siguientes esperan el hueco y se agrupan
        }
        // una tecla corta la espera: sale en cuanto llega (mucho antes que el hueco de 1,5 s)
        let t1 = Instant::now();
        t.send("kd 4", false).unwrap();
        t.flush().unwrap();
        assert!(t1.elapsed() < Duration::from_millis(1000), "tecla retenida {:?}", t1.elapsed());
        let w = d.writes();
        assert!(w.len() <= 3, "el movimiento no se agrupó: {} escrituras para 61 movimientos + 1 tecla", w.len());
        // orden conservado: la tecla es lo último que sale (trama [len=4]"kd 4")
        let flat: Vec<u8> = w.concat();
        assert!(flat.ends_with(&[4, b'k', b'd', b' ', b'4']), "{flat:?}");
    }

    /// Escritura lenta (con respuesta, como en macOS): el hueco de movimiento cuenta desde el INICIO de la escritura
    /// anterior, así que el movimiento que esperaba sale en cuanto vuelve la escritura en vez de esperar otro hueco.
    #[test]
    fn slow_write_does_not_add_another_motion_gap() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let d = MockDongle::new();
        let entered = Arc::new(AtomicBool::new(false));
        let stamps: Arc<Mutex<Vec<(Instant, Instant)>>> = Arc::default();
        let (e2, s2) = (entered.clone(), stamps.clone());
        d.set_responder(move |w| {
            let t0 = Instant::now();
            if w.starts_with(b"\x06mm") && !e2.swap(true, Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1200)); // primera escritura de movimiento: muy lenta
            }
            s2.lock().unwrap().push((t0, Instant::now()));
            vec![]
        });
        let opts = BleOptions { move_gap: Duration::from_millis(1000), ..fast() };
        let mut t = BleTransport::open(d.connector(), Box::new(TestCodec), opts, Duration::from_secs(20)).unwrap();
        t.send("mm 1 0", false).unwrap();
        wait(|| entered.load(Ordering::SeqCst));
        t.send("mm 2 0", false).unwrap(); // llega mientras la primera escritura está en curso
        wait(|| stamps.lock().unwrap().len() >= 2);
        let s = stamps.lock().unwrap();
        let gap = s[1].0.saturating_duration_since(s[0].1);
        // antes: ~1000 ms (otro hueco entero contado desde el final de la escritura); ahora: lo que tarde el hilo
        assert!(gap < Duration::from_millis(500), "el movimiento esperó {gap:?} tras una escritura lenta");
    }

    #[test]
    fn event_to_write_latency_is_recorded_and_small() {
        let d = MockDongle::new();
        let mut t = open(&d);
        crate::latency::reset();
        for _ in 0..200 {
            crate::latency::mark_event();
            t.send("kd 4", false).unwrap();
            t.flush().unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        let s = crate::latency::snapshot();
        println!("evento->write (sim): p50 {:.2} p99 {:.2} max {:.2} ms, n={}", s.ev_p50_ms, s.ev_p99_ms, s.ev_max_ms, s.ev_n);
        assert!(s.ev_n >= 100 && s.ev_p50_ms < 500.0, "{s:?}");
    }

    #[test]
    fn reply_commands_get_their_evt_reply() {
        let d = MockDongle::new();
        d.set_responder(|w| if &w[1..] == b"status" { vec![b"Rhost=1 leds=0x02 hidready=1".to_vec()] } else { vec![] });
        let mut t = open(&d);
        let r = t.send("status", true).unwrap().unwrap();
        assert_eq!(r, "host=1 leds=0x02 hidready=1");
        assert!(crate::protocol::parse_status(&r).unwrap()["hidready"].as_bool().unwrap());
    }

    #[test]
    fn pushed_status_becomes_event_and_ping_measures_rtt() {
        let d = MockDongle::new();
        d.set_responder(|w| {
            if w[0] == b'p' {
                let mut r = vec![b'P'];
                r.extend_from_slice(&w[1..5]);
                vec![r]
            } else {
                vec![]
            }
        });
        let mut t = open(&d);
        d.notify(b"Shost=1 leds=0x01");
        let rtt = t.ping().unwrap();
        assert!(rtt < Duration::from_secs(10));
        let evs = t.poll_events();
        assert!(evs.contains(&TEvent::StatusLine("host=1 leds=0x01".into())), "{evs:?}");
        assert!(evs.iter().any(|e| matches!(e, TEvent::Rtt(_))));
    }

    /// `ping_nowait` vuelve sin esperar al pong (aunque tarde) y el RTT llega igualmente como evento.
    #[test]
    fn ping_nowait_does_not_block_and_rtt_arrives_as_event() {
        let d = MockDongle::new(); // sin respondedor: el pong no llega solo (un `ping()` esperaría hasta el plazo)
        let mut t = open(&d);
        let t0 = Instant::now();
        t.ping_nowait().unwrap();
        assert!(t0.elapsed() < Duration::from_millis(500), "ping_nowait esperó {:?}", t0.elapsed());
        wait(|| d.writes().iter().any(|w| w[0] == b'p'));
        let _ = t.poll_events();
        // el dongle contesta tarde (primer ping = secuencia 1): el RTT aparece en los eventos
        d.notify(&[b"P".as_slice(), &1u32.to_le_bytes()].concat());
        let t1 = Instant::now();
        while !t.poll_events().iter().any(|e| matches!(e, TEvent::Rtt(_))) {
            assert!(t1.elapsed() < Duration::from_secs(20), "no llegó el RTT");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn reconnects_by_itself_after_link_loss_and_backs_off() {
        let d = MockDongle::new();
        let mut t = open(&d);
        assert_eq!(d.connects(), 1);
        d.fail_next_connects(2); // el dongle tarda en volver (reinicio al flashear)
        d.drop_link("el dongle se reinició");
        wait(|| d.connects() == 2 && t.link_state().map(|s| s.is_connected()).unwrap_or(false));
        let evs = t.poll_events();
        let seq: Vec<&str> = evs
            .iter()
            .filter_map(|e| match e {
                TEvent::Link(LinkState::Connected { .. }) => Some("C"),
                TEvent::Link(LinkState::Reconnecting { .. }) => Some("R"),
                _ => None,
            })
            .collect();
        assert_eq!(seq.first(), Some(&"C"));
        assert!(seq.contains(&"R"), "{seq:?}");
        assert_eq!(seq.last(), Some(&"C"));
        t.send("kd 4", false).unwrap();
        t.flush().unwrap();
        assert!(!d.writes().is_empty());
    }

    #[test]
    fn send_while_down_is_dropped_and_flush_reports_it() {
        let d = MockDongle::new();
        let mut t = open(&d);
        d.fail_next_connects(1000);
        d.drop_link("fuera de alcance");
        wait(|| !t.link_state().unwrap().is_connected());
        assert!(t.send("kd 4", false).unwrap().is_none());
        assert!(matches!(t.flush(), Err(Error::Transport(_))));
        assert!(t.send("status", true).is_err());
        assert!(t.ping().is_err());
    }

    #[test]
    fn write_failure_triggers_reconnect() {
        let d = MockDongle::new();
        let mut t = open(&d);
        d.fail_next_write();
        t.send("kd 4", false).unwrap();
        wait(|| d.connects() == 2 && t.link_state().map(|s| s.is_connected()).unwrap_or(false));
    }

    #[test]
    fn pending_spec_codec_refuses_to_invent_frames() {
        let d = MockDongle::new();
        let mut t = BleTransport::open(d.connector(), Box::new(PendingSpec), fast(), Duration::from_secs(20)).unwrap();
        let e = t.send("status", true).unwrap_err();
        assert!(e.message().contains("BLE v1"), "{e}");
    }
}
