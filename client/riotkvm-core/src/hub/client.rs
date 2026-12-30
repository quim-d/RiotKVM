//! Lado del cliente (CLI, MCP): un [`Transport`] que pasa por el dueño del dongle.

use super::net::{self, Stream};
use super::{json_err, Shot, ShotOpts, WaitOpts};
use crate::error::{Error, Result};
use crate::transport::select::Choice;
use crate::transport::{Confirm, Trace, Transport};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Quién se conecta (sale en la petición de permiso y en el historial).
#[derive(Debug, Clone)]
pub struct Who {
    pub name: String,
}

impl Who {
    /// `RIOTKVM_AGENT` o el nombre por defecto.
    pub fn new(default: &str) -> Who {
        Who { name: crate::config::env("AGENT").filter(|n| !n.trim().is_empty()).unwrap_or_else(|| default.into()) }
    }
}

#[derive(Debug, Clone)]
pub struct HubInfo {
    /// `gui` o `daemon`.
    pub host: String,
    pub version: String,
    pub pid: u64,
    pub clients: u64,
}

pub struct HubTransport {
    r: BufReader<Stream>,
    w: BufWriter<Stream>,
    name: String,
    pub info: HubInfo,
    trace: Arc<Trace>,
}

const REPLY: Duration = Duration::from_secs(20);

fn gone(e: impl std::fmt::Display) -> Error {
    Error::Transport(format!("se ha cortado la conexión con quien comparte el dongle (la ventana de RiotKVM o el servicio): {e}"))
}

/// Conecta con quien comparta el dongle en `dir` (por defecto, el del usuario). `Ok(None)` = nadie.
pub fn connect(dir: Option<&Path>, who: &Who) -> Result<Option<HubTransport>> {
    let Some(dir) = dir.map(PathBuf::from).or_else(net::default_dir) else { return Ok(None) };
    let Some((s, token)) = net::dial(&dir) else { return Ok(None) };
    let r = BufReader::new(s.try_clone().map_err(gone)?);
    let mut t = HubTransport {
        r,
        w: BufWriter::new(s),
        name: "hub".into(),
        info: HubInfo { host: String::new(), version: String::new(), pid: 0, clients: 0 },
        trace: Arc::new(Trace::new(Trace::CAP)),
    };
    let v = t.call(json!({ "op": "hello", "v": super::VERSION, "token": token, "name": who.name, "pid": std::process::id() }), Duration::from_secs(5))?;
    t.info = HubInfo {
        host: v["host"].as_str().unwrap_or("").into(),
        version: v["version"].as_str().unwrap_or("").into(),
        pid: v["pid"].as_u64().unwrap_or(0),
        clients: v["clients"].as_u64().unwrap_or(1),
    };
    Ok(Some(t))
}

/// ¿Quién comparte el dongle ahora mismo?
pub fn running() -> Option<HubInfo> {
    connect(None, &Who { name: "consulta".into() }).ok().flatten().map(|t| t.info.clone())
}

/// Como [`connect`], arrancando `exe args...` (el servicio) si no hay nadie. `Ok(None)` = no se pudo arrancar.
pub fn connect_or_spawn(who: &Who, exe: &Path, args: &[String]) -> Result<Option<HubTransport>> {
    if let Some(mut t) = connect(None, who)? {
        if t.info.host != "daemon" || t.info.version == env!("CARGO_PKG_VERSION") {
            return Ok(Some(t));
        }
        t.quit()?; // quedó en marcha el de una versión anterior
    }
    if !super::daemon::spawn_detached(exe, args) {
        return Ok(None);
    }
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(5) {
        if let Some(t) = connect(None, who)? {
            return Ok(Some(t));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(None)
}

impl HubTransport {
    fn put(&mut self, v: &Value) -> Result<()> {
        writeln!(self.w, "{v}").map_err(gone)
    }

    fn call(&mut self, v: Value, timeout: Duration) -> Result<Value> {
        self.put(&v)?;
        self.w.flush().map_err(gone)?;
        self.r.get_ref().set_read_timeout(Some(timeout)).map_err(gone)?;
        let mut line = String::new();
        match self.r.read_line(&mut line) {
            Ok(0) => return Err(gone("ha cerrado")),
            Ok(_) => {}
            Err(e) => return Err(gone(e)),
        }
        let v: Value = serde_json::from_str(&line).map_err(gone)?;
        if v["ok"] == true {
            Ok(v)
        } else {
            Err(json_err(&v))
        }
    }

    /// Pide el enlace con el dongle (y el permiso de la persona, si lo tiene la ventana).
    pub fn open(&mut self, timeout: Duration) -> Result<()> {
        let v = self.call(json!({ "op": "open", "timeout": timeout.as_secs_f64() }), timeout * 2 + Duration::from_secs(75))?;
        self.name = format!("{} vía {}", v["transport"].as_str().unwrap_or("?"), if self.info.host == "gui" { "la ventana" } else { "el servicio" });
        Ok(())
    }

    pub fn state(&mut self) -> Result<Value> {
        self.call(json!({ "op": "state" }), REPLY)
    }

    /// Tras un corte de la persona (ver `Control`), confirma que el agente sabe cómo ha quedado la pantalla.
    pub fn ack(&mut self) -> Result<()> {
        self.call(json!({ "op": "ack" }), REPLY + Duration::from_secs(75)).map(|_| ())
    }

    /// Cierra el servicio y espera a que suelte el dongle.
    pub fn quit(&mut self) -> Result<()> {
        self.call(json!({ "op": "quit" }), REPLY)?;
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(8) {
            match net::default_dir().map(|d| net::bind(&d)) {
                Some(Ok(None)) => std::thread::sleep(Duration::from_millis(30)), // aún vivo
                _ => return Ok(()),
            }
        }
        Err(Error::Transport("el servicio no termina".into()))
    }

    pub fn shot(&mut self, o: &ShotOpts) -> Result<Shot> {
        let v = self.call(json!({ "op": "shot", "maxWidth": o.max_width, "png": o.png, "quality": o.quality, "settleMs": o.settle_ms }), Duration::from_secs(90))?;
        let n = v["bytes"].as_u64().unwrap_or(0).min(64 << 20);
        let mut data = vec![0; n as usize];
        self.r.read_exact(&mut data).map_err(gone)?;
        let pair = |k: &str| (v[k][0].as_u64().unwrap_or(0) as u32, v[k][1].as_u64().unwrap_or(0) as u32);
        Ok(Shot {
            mime: v["mime"].as_str().unwrap_or("").into(),
            data,
            size: pair("size"),
            source: pair("source"),
            seq: v["seq"].as_u64().unwrap_or(0),
            age_ms: v["ageMs"].as_u64().unwrap_or(0),
            desc: v["desc"].as_str().unwrap_or("").into(),
            black: v["black"] == true,
        })
    }

    /// true = ocurrió; false = venció el plazo.
    pub fn wait_screen(&mut self, o: &WaitOpts) -> Result<bool> {
        let v = self.call(json!({ "op": "wait", "change": o.change, "timeout": o.timeout, "quiet": o.quiet }), Duration::from_secs_f64(o.timeout) + Duration::from_secs(90))?;
        Ok(v["done"] == true)
    }
}

impl Transport for HubTransport {
    fn name(&self) -> &str {
        &self.name
    }

    fn send(&mut self, line: &str, wait: bool) -> Result<Option<String>> {
        let t0 = Instant::now();
        if !wait {
            self.put(&json!({ "op": "send", "line": line }))?;
            self.trace.record(line.into(), t0, t0, Instant::now(), true);
            return Ok(None);
        }
        let r = self.call(json!({ "op": "send", "line": line, "wait": true }), Duration::from_secs(90));
        self.trace.record(line.into(), t0, t0, Instant::now(), r.is_ok());
        r.map(|v| Some(v["reply"].as_str().unwrap_or("").to_string()))
    }

    fn flush(&mut self) -> Result<()> {
        self.call(json!({ "op": "flush" }), Duration::from_secs(90)).map(|_| ())
    }

    fn confirm(&mut self) -> Result<Confirm> {
        self.call(json!({ "op": "confirm" }), Duration::from_secs(90)).map(|v| Confirm::parse(v["confirm"].as_str().unwrap_or("")))
    }

    fn annotate(&mut self, what: &str) {
        let _ = self.put(&json!({ "op": "note", "text": what }));
    }

    fn ping(&mut self) -> Result<Duration> {
        self.call(json!({ "op": "ping" }), REPLY).map(|v| Duration::from_micros(v["us"].as_u64().unwrap_or(0)))
    }

    fn trace(&self) -> Option<Arc<Trace>> {
        Some(self.trace.clone())
    }

    fn close(&mut self) -> Result<()> {
        self.w.flush().map_err(gone)?;
        let _ = self.w.get_ref().shutdown(std::net::Shutdown::Both);
        Ok(())
    }
}

/// Enlace compartido para `choice`, arrancando el servicio si no hay nadie. `None` = abrir directamente: puerto serie, mock,
/// `RIOTKVM_DIRECT=1` o no se pudo arrancar. Un error del dueño (sin dongle, control de la persona...) NO se esquiva.
pub fn open_shared(choice: &Choice, who: &Who, timeout: Duration) -> Result<Option<HubTransport>> {
    let port = match choice {
        Choice::Auto => "auto",
        Choice::Ble => "ble",
        Choice::BleMock if crate::config::env("SHARE_MOCK").is_some() => "ble-mock", // pruebas
        _ => return Ok(None),
    };
    if direct() {
        return Ok(None);
    }
    let Ok(exe) = std::env::current_exe() else { return Ok(None) };
    let args: Vec<String> = ["daemon", "run", "--port", port].map(String::from).into();
    let Some(mut t) = connect_or_spawn(who, &exe, &args)? else { return Ok(None) };
    t.open(timeout)?;
    Ok(Some(t))
}

/// `RIOTKVM_DIRECT=1`: no usar ni arrancar el servicio.
pub fn direct() -> bool {
    crate::config::env("DIRECT").is_some_and(|v| !matches!(v.trim(), "" | "0" | "false"))
}
