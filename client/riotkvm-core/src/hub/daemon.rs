//! Servicio en segundo plano: mantiene el enlace cuando la ventana no está abierta. Lo arranca solo la CLI o el MCP y
//! termina al rato de no usarse.

use super::control::Control;
use super::server::{serve, Host};
use super::Screen;
use crate::error::{Error, Result};
use crate::transport::select::{self, Choice};
use crate::transport::{Confirm, Transport};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct DaemonOpts {
    pub choice: Choice,
    /// Sin clientes ni órdenes durante este tiempo, termina.
    pub idle: Duration,
}

impl DaemonOpts {
    pub fn new(choice: Choice) -> DaemonOpts {
        let idle = crate::config::env("DAEMON_IDLE").and_then(|v| v.parse().ok()).unwrap_or(300u64).clamp(1, 86_400);
        DaemonOpts { choice, idle: Duration::from_secs(idle) }
    }
}

#[derive(Default)]
struct Link {
    t: Option<Box<dyn Transport>>,
    /// Primer error de un envío sin espera.
    err: Option<Error>,
}

struct Daemon {
    choice: Choice,
    link: Mutex<Link>,
    epoch: Arc<AtomicU64>,
    last: Mutex<Instant>,
}

impl Daemon {
    /// Ejecuta sobre el enlace abierto. Si no se recupera solo (serie) y falla, se cierra para reabrirlo la próxima vez.
    fn with<T>(&self, f: impl FnOnce(&mut Link) -> Result<T>) -> Result<T> {
        *self.last.lock().unwrap() = Instant::now();
        let mut l = self.link.lock().unwrap();
        if l.t.is_none() {
            l.err = None;
            return Err(Error::Transport("sin enlace con el dongle".into()));
        }
        let r = f(&mut l);
        if matches!(r, Err(Error::Transport(_))) && !l.t.as_ref().unwrap().self_healing() {
            if let Some(mut t) = l.t.take() {
                let _ = t.close();
            }
        }
        *self.last.lock().unwrap() = Instant::now();
        r
    }

    fn valid(&self, epoch: u64) -> Result<()> {
        if self.epoch.load(Ordering::SeqCst) == epoch {
            Ok(())
        } else {
            Err(Error::Paused("orden descartada: el agente ha perdido el control".into()))
        }
    }
}

/// Espera a que un enlace que se recupera solo esté en pie.
fn wait_up(t: &dyn Transport, timeout: Duration) -> bool {
    let t0 = Instant::now();
    loop {
        if t.link_state().map(|s| s.is_connected()).unwrap_or(true) {
            return true;
        }
        if t0.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl Host for Daemon {
    fn kind(&self) -> &'static str {
        "daemon"
    }

    fn open(&self, timeout: Duration) -> Result<String> {
        let mut l = self.link.lock().unwrap();
        if let Some(t) = &l.t {
            if wait_up(t.as_ref(), timeout) {
                return Ok(t.name().to_string());
            }
            if let Some(mut t) = l.t.take() {
                let _ = t.close(); // se rinde: se abre de cero
            }
        }
        // un anuncio perdido o un enlace que cae nada más conectar es normal en BLE: segundo intento
        let mut r = select::open(&self.choice, timeout);
        if r.is_err() && !matches!(self.choice, Choice::Serial(_)) {
            r = select::open(&self.choice, timeout);
        }
        let t = r?;
        let name = t.name().to_string();
        *l = Link { t: Some(t), err: None };
        *self.last.lock().unwrap() = Instant::now();
        Ok(name)
    }

    fn send(&self, epoch: u64, line: String) {
        let r = self.with(|l| {
            self.valid(epoch)?;
            if l.err.is_none() {
                if let Err(e) = l.t.as_mut().unwrap().send(&line, false) {
                    l.err = Some(e);
                }
            }
            Ok(())
        });
        if let Err(e) = r {
            self.link.lock().unwrap().err.get_or_insert(e);
        }
    }

    fn ask(&self, epoch: u64, line: String) -> Result<String> {
        self.with(|l| {
            self.valid(epoch)?;
            l.err.take().map_or(Ok(()), Err)?;
            Ok(l.t.as_mut().unwrap().send(&line, true)?.unwrap_or_default())
        })
    }

    fn flush(&self, _epoch: u64) -> Result<()> {
        self.with(|l| {
            let r = l.t.as_mut().unwrap().flush();
            l.err.take().map_or(r, Err)
        })
    }

    fn confirm(&self, _epoch: u64) -> Result<Confirm> {
        self.with(|l| {
            let r = l.t.as_mut().unwrap().confirm();
            l.err.take().map_or(r, Err)
        })
    }

    fn ping(&self) -> Result<Duration> {
        self.with(|l| l.t.as_mut().unwrap().ping())
    }

    fn release(&self) {
        let _ = self.with(|l| {
            l.err = None;
            let t = l.t.as_mut().unwrap();
            let _ = t.confirm(); // lo que ya estaba enviado llega antes de soltar
            t.send("kall", false)?;
            t.confirm()
        });
    }
}

/// Atiende hasta que se lo pidan (`quit`) o pase `idle` sin uso. `Ok(false)` = ya lo comparte otro proceso.
pub fn run_daemon(opts: DaemonOpts, screen: Arc<dyn Screen>) -> Result<bool> {
    let control = Control::new(false);
    let host = Arc::new(Daemon { choice: opts.choice, link: Mutex::new(Link::default()), epoch: control.epoch(), last: Mutex::new(Instant::now()) });
    let srv = serve(None, host.clone(), screen, control.clone()).map_err(|e| Error::Transport(format!("socket local: {e}")))?;
    let Some(srv) = srv else { return Ok(false) };
    while !srv.quitting() {
        std::thread::sleep(Duration::from_millis(50));
        if control.clients() > 0 {
            *host.last.lock().unwrap() = Instant::now();
        } else if host.last.lock().unwrap().elapsed() > opts.idle {
            break;
        }
    }
    if let Some(mut t) = host.link.lock().unwrap().t.take() {
        let _ = t.confirm();
        let _ = t.close();
    }
    if let Some(d) = super::net::default_dir() {
        let _ = std::fs::remove_file(d.join("sock"));
    }
    Ok(true)
}

/// Arranca `exe args...` sin consola, sin heredar la entrada/salida y a salvo del Ctrl+C del terminal.
pub(super) fn spawn_detached(exe: &Path, args: &[String]) -> bool {
    use std::process::{Command, Stdio};
    let mut c = Command::new(exe);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::CommandExt;
        use windows::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT};
        // si el servicio heredara nuestras tuberías, quien lea la salida de `riotkvm` no vería el final hasta que muriese
        for h in [std::io::stdin().as_raw_handle(), std::io::stdout().as_raw_handle(), std::io::stderr().as_raw_handle()] {
            if !h.is_null() {
                let _ = unsafe { SetHandleInformation(HANDLE(h), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) };
            }
        }
        c.creation_flags(0x0800_0000 | 0x0000_0200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
    }
    c.spawn().is_ok()
}
