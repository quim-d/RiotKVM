//! Socket local: Unix, un socket en un directorio 0700 del usuario; Windows, 127.0.0.1 con una clave aleatoria en un
//! fichero de `%APPDATA%`. Un fichero bloqueado garantiza un solo dueño.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(windows)]
pub type Stream = std::net::TcpStream;
#[cfg(windows)]
type RawListener = std::net::TcpListener;
#[cfg(unix)]
pub type Stream = std::os::unix::net::UnixStream;
#[cfg(unix)]
type RawListener = std::os::unix::net::UnixListener;

pub fn default_dir() -> Option<PathBuf> {
    Some(crate::config::state_dir()?.join("hub"))
}

pub struct Listener {
    raw: RawListener,
    /// Clave que el cliente debe presentar (vacía en Unix: ya protegen los permisos).
    pub token: String,
    addr: PathBuf,
    _lock: File,
}

/// `Ok(None)` = ya hay otro proceso compartiendo el dongle.
pub fn bind(dir: &Path) -> io::Result<Option<Listener>> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let lock = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    let addr = dir.join("sock");
    let _ = std::fs::remove_file(&addr); // resto de un proceso muerto: el bloqueo es nuestro
    #[cfg(unix)]
    let (raw, token) = {
        use std::os::unix::fs::PermissionsExt;
        let l = RawListener::bind(&addr)?;
        std::fs::set_permissions(&addr, std::fs::Permissions::from_mode(0o600))?;
        (l, String::new())
    };
    #[cfg(windows)]
    let (raw, token) = {
        let l = RawListener::bind(("127.0.0.1", 0))?;
        let token = random_token();
        std::fs::write(&addr, format!("{} {token}", l.local_addr()?.port()))?;
        (l, token)
    };
    Ok(Some(Listener { raw, token, addr, _lock: lock }))
}

impl Listener {
    pub fn accept(&self) -> io::Result<Stream> {
        self.raw.accept().map(|(s, _)| s)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.addr);
    }
}

/// Conecta con quien comparta el dongle; `None` = nadie. Devuelve también la clave que hay que presentar.
pub fn dial(dir: &Path) -> Option<(Stream, String)> {
    let addr = dir.join("sock");
    #[cfg(unix)]
    let r = Stream::connect(addr).ok().map(|s| (s, String::new()));
    #[cfg(windows)]
    let r = std::fs::read_to_string(addr).ok().and_then(|t| {
        let (port, token) = t.trim().split_once(' ')?;
        let s = Stream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], port.parse().ok()?)), Duration::from_secs(1)).ok()?;
        let _ = s.set_nodelay(true);
        Some((s, token.to_string()))
    });
    let (s, token) = r?;
    let _ = s.set_write_timeout(Some(Duration::from_secs(20)));
    Some((s, token))
}

/// 128 bits del generador del sistema (las claves de `RandomState` salen de ahí).
#[cfg(windows)]
fn random_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let r = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    // dos estados creados en hilos distintos: en un mismo hilo comparten la semilla
    let other = std::thread::spawn(r).join().unwrap_or_default();
    format!("{:016x}{:016x}", r(), other)
}
