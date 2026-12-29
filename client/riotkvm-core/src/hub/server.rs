//! Lado del dueño del dongle: atiende a cada cliente en su hilo.

use super::control::Control;
use super::net::{self, Stream};
use super::{err_json, Screen, ShotOpts, WaitOpts};
use crate::error::{Error, Result};
use crate::transport::Confirm;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Quien tiene el dongle. `epoch`: sello de [`Control`]; si ya no es el vigente la orden se descarta con `Paused`.
pub trait Host: Send + Sync {
    /// `gui` o `daemon`.
    fn kind(&self) -> &'static str;
    /// Deja el enlace listo (conecta si hace falta) y dice por dónde va (`ble`, `serial`...).
    fn open(&self, timeout: Duration) -> Result<String>;
    /// Encola una orden sin esperar; el error sale en `flush`/`confirm`.
    fn send(&self, epoch: u64, line: String);
    fn ask(&self, epoch: u64, line: String) -> Result<String>;
    fn flush(&self, epoch: u64) -> Result<()>;
    fn confirm(&self, epoch: u64) -> Result<Confirm>;
    fn ping(&self) -> Result<Duration>;
    /// Suelta todo (el agente se fue con algo pulsado).
    fn release(&self);
}

/// Tope de una línea de petición.
const MAX_LINE: u64 = 64 * 1024;
const AUTH_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Server {
    pub control: Arc<Control>,
    quit: Arc<AtomicBool>,
}

impl Server {
    /// ¿Han pedido cerrar (`quit`)?
    pub fn quitting(&self) -> bool {
        self.quit.load(Ordering::SeqCst)
    }
}

/// Empieza a atender en `dir` (por defecto el del usuario). `Ok(None)` = ya lo comparte otro proceso.
pub fn serve(dir: Option<&Path>, host: Arc<dyn Host>, screen: Arc<dyn Screen>, control: Arc<Control>) -> std::io::Result<Option<Server>> {
    let dir = match dir {
        Some(d) => d.to_path_buf(),
        None => net::default_dir().ok_or_else(|| std::io::Error::other("sin directorio de estado"))?,
    };
    let Some(listener) = net::bind(&dir)? else { return Ok(None) };
    let quit = Arc::new(AtomicBool::new(false));
    let (q, c) = (quit.clone(), control.clone());
    std::thread::Builder::new().name("riotkvm-hub".into()).spawn(move || {
        let next = AtomicU64::new(1);
        loop {
            let Ok(s) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            if q.load(Ordering::SeqCst) {
                break;
            }
            let conn = Conn {
                id: next.fetch_add(1, Ordering::Relaxed),
                name: String::new(),
                host: host.clone(),
                screen: screen.clone(),
                control: c.clone(),
                quit: q.clone(),
                token: listener.token.clone(),
                held: HashSet::new(),
                noted: false,
                err: None,
            };
            let _ = std::thread::Builder::new().name("riotkvm-hub-conn".into()).spawn(move || conn.run(s));
        }
    })?;
    Ok(Some(Server { control, quit }))
}

struct Conn {
    id: u64,
    name: String,
    host: Arc<dyn Host>,
    screen: Arc<dyn Screen>,
    control: Arc<Control>,
    quit: Arc<AtomicBool>,
    token: String,
    /// Teclas y botones que este cliente ha dejado pulsados.
    held: HashSet<String>,
    noted: bool,
    /// Primer rechazo de un `send` sin espera.
    err: Option<Error>,
}

impl Conn {
    fn run(mut self, s: Stream) {
        let Ok(rs) = s.try_clone() else { return };
        let mut r = BufReader::new(rs);
        let mut w = s;
        let mut line = Vec::new();
        loop {
            line.clear();
            match (&mut r).take(MAX_LINE).read_until(b'\n', &mut line) {
                Ok(n) if n > 0 && line.ends_with(b"\n") => {}
                _ => break,
            }
            let Ok(req) = serde_json::from_slice::<Value>(&line) else { break };
            if self.name.is_empty() && req["op"] != "hello" {
                break;
            }
            let (reply, data) = match self.handle(&req) {
                Ok(None) => continue,
                Ok(Some((mut v, data))) => {
                    v["ok"] = json!(true);
                    (v, data)
                }
                Err(e) => (err_json(&e), Vec::new()),
            };
            let mut out = reply.to_string().into_bytes();
            out.push(b'\n');
            out.extend_from_slice(&data);
            if w.write_all(&out).is_err() || self.quit.load(Ordering::SeqCst) {
                break;
            }
        }
        if !self.held.is_empty() {
            self.host.release();
        }
        if !self.name.is_empty() {
            self.control.leave(self.id);
        }
    }

    fn track(&mut self, line: &str) {
        let mut t = line.split(' ');
        match (t.next().unwrap_or(""), t.next().unwrap_or("")) {
            ("kd", k) => {
                self.held.insert(k.to_ascii_lowercase());
            }
            ("ku", k) => {
                self.held.remove(&k.to_ascii_lowercase());
            }
            (b @ ("mbr" | "mba"), m) => {
                if m == "0" {
                    self.held.remove(b);
                } else {
                    self.held.insert(b.into());
                }
            }
            ("kall", _) => self.held.clear(),
            _ => {}
        }
    }

    fn take_err(&mut self) -> Result<()> {
        self.err.take().map_or(Ok(()), Err)
    }

    /// `None` = sin respuesta.
    fn handle(&mut self, q: &Value) -> Result<Option<(Value, Vec<u8>)>> {
        let txt = |k: &str| q[k].as_str().unwrap_or("").to_string();
        let secs = |k: &str, d: f64| Duration::from_secs_f64(q[k].as_f64().filter(|v| v.is_finite()).unwrap_or(d).clamp(0.0, 3600.0));
        let v = match q["op"].as_str().unwrap_or("") {
            "hello" => {
                if q["token"].as_str().unwrap_or("") != self.token {
                    return Err(Error::Usage("clave del socket incorrecta".into()));
                }
                if q["v"].as_u64() != Some(super::VERSION) {
                    return Err(Error::Usage(format!("versión del socket incompatible (esta es la {})", super::VERSION)));
                }
                if self.name.is_empty() {
                    let n: String = txt("name").chars().filter(|c| !c.is_control()).take(60).collect();
                    self.name = if n.trim().is_empty() { "agente".into() } else { n };
                    self.control.join(self.id, &self.name);
                }
                json!({ "host": self.host.kind(), "version": env!("CARGO_PKG_VERSION"), "clients": self.control.clients(), "pid": std::process::id() })
            }
            "quit" => {
                if self.host.kind() != "daemon" {
                    return Err(Error::Usage("el dongle lo tiene la ventana de RiotKVM: ciérrala a mano".into()));
                }
                self.quit.store(true, Ordering::SeqCst);
                json!({})
            }
            "auth" => {
                self.control.authorize(&self.name, AUTH_TIMEOUT)?;
                json!({})
            }
            "open" => {
                self.control.authorize(&self.name, AUTH_TIMEOUT)?;
                json!({ "transport": self.host.open(secs("timeout", 8.0))? })
            }
            "note" => {
                self.noted = true;
                self.control.log(&self.name, txt("text").chars().filter(|c| !c.is_control()).take(120).collect());
                return Ok(None);
            }
            "send" => {
                let line = txt("line");
                let wait = q["wait"] == true;
                if line.contains(['\n', '\r']) {
                    return Err(Error::Usage("la orden no puede contener saltos de línea".into()));
                }
                let r = self.control.authorize(&self.name, AUTH_TIMEOUT).and_then(|_| {
                    // leer el estado no es actuar: se puede aunque mande la persona
                    if matches!(line.split(' ').next(), Some("status" | "info" | "stats" | "heap")) {
                        Ok(self.control.epoch().load(Ordering::SeqCst))
                    } else {
                        self.control.gate(self.id)
                    }
                });
                let epoch = match r {
                    Ok(e) => e,
                    Err(e) if wait => return Err(e),
                    Err(e) => {
                        self.err.get_or_insert(e);
                        return Ok(None);
                    }
                };
                self.track(&line);
                if !self.noted {
                    self.noted = true;
                    self.control.log(&self.name, "órdenes directas al dongle".into());
                }
                if !wait {
                    if self.err.is_none() {
                        self.host.send(epoch, line); // tras un rechazo no se envía nada más hasta que el cliente lo sepa
                    }
                    return Ok(None);
                }
                json!({ "reply": self.host.ask(epoch, line)? })
            }
            "flush" | "confirm" => {
                self.take_err()?;
                let epoch = self.control.epoch().load(Ordering::SeqCst);
                if q["op"] == "flush" {
                    self.host.flush(epoch)?;
                    json!({})
                } else {
                    json!({ "confirm": self.host.confirm(epoch)?.name() })
                }
            }
            "ping" => json!({ "us": self.host.ping()?.as_micros() as u64 }),
            "shot" => {
                self.control.authorize(&self.name, AUTH_TIMEOUT)?;
                self.control.may_look()?;
                let d = ShotOpts::default();
                let s = self.screen.shot(&ShotOpts {
                    max_width: q["maxWidth"].as_u64().unwrap_or(d.max_width as u64).clamp(64, 7680) as u32,
                    png: q["png"] == true,
                    quality: q["quality"].as_u64().unwrap_or(d.quality as u64).clamp(10, 100) as u8,
                    settle_ms: q["settleMs"].as_u64().unwrap_or(0).min(10_000),
                })?;
                self.control.may_look()?; // por si ha entrado en modo privado mientras tanto
                self.control.log(&self.name, "captura de pantalla".into());
                self.control.seen(&self.name);
                let head = json!({ "mime": s.mime, "bytes": s.data.len(), "size": [s.size.0, s.size.1], "source": [s.source.0, s.source.1], "seq": s.seq, "ageMs": s.age_ms, "desc": s.desc, "black": s.black });
                return Ok(Some((head, s.data)));
            }
            "wait" => {
                self.control.authorize(&self.name, AUTH_TIMEOUT)?;
                let o = WaitOpts { change: q["change"] == true, timeout: secs("timeout", 30.0).as_secs_f64(), quiet: secs("quiet", 1.0).as_secs_f64() };
                let (c, quit) = (self.control.clone(), self.quit.clone());
                let gone = || c.private() || quit.load(Ordering::SeqCst);
                self.control.may_look()?;
                let done = self.screen.wait(&o, &gone)?;
                self.control.may_look()?;
                json!({ "done": done })
            }
            "ack" => {
                self.control.authorize(&self.name, AUTH_TIMEOUT)?;
                self.control.seen(&self.name);
                json!({})
            }
            "state" => {
                let who = match self.control.holder() {
                    super::Holder::Agent => "agent",
                    super::Holder::Human(super::Why::Stopped) => "stopped",
                    super::Holder::Human(_) => "human",
                };
                json!({ "control": who, "private": self.control.private(), "clients": self.control.clients(), "mustLook": self.control.must_look(&self.name) })
            }
            o => return Err(Error::Usage(format!("operación desconocida {o:?}"))),
        };
        Ok(Some((v, Vec::new())))
    }
}

/// La ventana como dueña del dongle: las órdenes de los agentes entran en la cola de su hilo de sesión.
pub struct SessionHost {
    tx: std::sync::Mutex<std::sync::mpsc::Sender<crate::session::Cmd>>,
    epoch: Arc<AtomicU64>,
}

impl SessionHost {
    /// Conecta `control` con la sesión (que avisará cuando la persona use el teclado o el ratón).
    pub fn new(tx: std::sync::mpsc::Sender<crate::session::Cmd>, control: Arc<Control>) -> SessionHost {
        let epoch = control.epoch();
        let _ = tx.send(crate::session::Cmd::Share(control));
        SessionHost { tx: std::sync::Mutex::new(tx), epoch }
    }

    fn put(&self, epoch: u64, op: crate::session::AgentOp) {
        let _ = self.tx.lock().unwrap().send(crate::session::Cmd::Agent(crate::session::AgentCmd { epoch: (self.epoch.clone(), epoch), op }));
    }

    fn call<T>(&self, epoch: u64, f: impl FnOnce(std::sync::mpsc::Sender<Result<T>>) -> crate::session::AgentOp) -> Result<T> {
        let (a, b) = std::sync::mpsc::channel();
        self.put(epoch, f(a));
        // la sesión puede estar pegando un texto largo de la persona
        b.recv_timeout(Duration::from_secs(60)).unwrap_or_else(|_| Err(Error::Transport("la ventana de RiotKVM no contesta".into())))
    }
}

impl Host for SessionHost {
    fn kind(&self) -> &'static str {
        "gui"
    }
    fn open(&self, timeout: Duration) -> Result<String> {
        let t0 = std::time::Instant::now();
        loop {
            match self.call(self.epoch.load(Ordering::SeqCst), |r| crate::session::AgentOp::Ask("status".into(), r)) {
                Ok(_) => return Ok("dongle".into()),
                Err(e) if t0.elapsed() >= timeout => return Err(Error::DeviceNotFound(format!("la ventana de RiotKVM no tiene enlace con el dongle: {e}"))),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }
    fn send(&self, epoch: u64, line: String) {
        self.put(epoch, crate::session::AgentOp::Send(line));
    }
    fn ask(&self, epoch: u64, line: String) -> Result<String> {
        self.call(epoch, |r| crate::session::AgentOp::Ask(line, r))
    }
    fn flush(&self, epoch: u64) -> Result<()> {
        self.call(epoch, crate::session::AgentOp::Flush)
    }
    fn confirm(&self, epoch: u64) -> Result<Confirm> {
        self.call(epoch, crate::session::AgentOp::Confirm)
    }
    fn ping(&self) -> Result<Duration> {
        self.call(0, crate::session::AgentOp::Ping)
    }
    fn release(&self) {
        self.put(self.epoch.load(Ordering::SeqCst), crate::session::AgentOp::Release);
    }
}
