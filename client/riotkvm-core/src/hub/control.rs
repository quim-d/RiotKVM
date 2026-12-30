//! Quién manda: el agente o la persona. Lo comparten el servidor del socket, el hilo de sesión y la ventana.

use crate::error::{Error, Result};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Un agente que no envía nada en este tiempo cede el turno a otro.
const LEASE: Duration = Duration::from_secs(2);
/// Lo que espera un agente a que otro termine.
const LEASE_WAIT: Duration = Duration::from_secs(20);
/// Tras usar la persona el teclado o el ratón, un agente que llega de nuevas no se cuela.
const HUMAN_BUSY: Duration = Duration::from_secs(3);
/// Un agente que actuó hace menos cuenta como presente (la CLI conecta y desconecta en cada orden).
const AGENT_RECENT: Duration = Duration::from_secs(120);
const HISTORY: usize = 300;
/// Un agente que actuó hace menos al quitarle el control puede haber dejado algo a medias (#3).
const CUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Usó el teclado o el ratón en la ventana.
    Input,
    /// Pulsó «Tomar control».
    Button,
    /// Pulsó «Parar agente».
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    Agent,
    Human(Why),
}

/// Entrada del historial. NUNCA contiene el texto tecleado.
#[derive(Debug, Clone)]
pub struct Hist {
    pub at: SystemTime,
    pub agent: String,
    pub what: String,
}

#[derive(Debug, Clone)]
struct Agent {
    name: String,
    last: Option<Instant>,
}

#[derive(Default)]
struct Inner {
    human: Option<Why>,
    private: bool,
    last_human: Option<Instant>,
    agents: BTreeMap<u64, Agent>,
    /// Último que actuó (aunque ya se haya desconectado).
    recent: Option<(String, Instant)>,
    lease: Option<(u64, Instant)>,
    history: VecDeque<Hist>,
    /// Permiso por nombre: decididos en esta sesión.
    allowed: HashSet<String>,
    denied: HashSet<String>,
    asking: Vec<String>,
    /// Agentes cortados a medias: no actúan hasta que miren la pantalla (captura) o lo confirmen (`ack`).
    must_look: HashSet<String>,
}

type Notify = Box<dyn Fn() + Send + Sync>;

/// Estado compartido del control. `epoch` cambia cada vez que la persona lo quita: lo que el agente tuviera en cola con
/// una época anterior se descarta.
pub struct Control {
    inner: Mutex<Inner>,
    cv: Condvar,
    epoch: Arc<AtomicU64>,
    /// true (la GUI): cada agente nuevo necesita permiso.
    ask: bool,
    notify: Mutex<Option<Notify>>,
}

impl std::fmt::Debug for Control {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Control({:?})", self.holder())
    }
}

/// Fichero con los nombres de agente permitidos siempre.
const ALLOWED: &str = "agents.txt";

impl Control {
    pub fn new(ask: bool) -> Arc<Control> {
        let mut inner = Inner::default();
        if ask {
            inner.allowed = crate::config::load(ALLOWED).unwrap_or_default().lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        }
        Arc::new(Control { inner: Mutex::new(inner), cv: Condvar::new(), epoch: Arc::new(AtomicU64::new(1)), ask, notify: Mutex::new(None) })
    }

    /// Se llama tras cada cambio (la ventana se repinta).
    pub fn set_notify(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.notify.lock().unwrap() = Some(Box::new(f));
    }

    fn changed(&self) {
        self.cv.notify_all();
        if let Some(n) = self.notify.lock().unwrap().as_ref() {
            n();
        }
    }

    pub fn epoch(&self) -> Arc<AtomicU64> {
        self.epoch.clone()
    }

    // ---- lado de la persona

    pub fn holder(&self) -> Holder {
        match self.inner.lock().unwrap().human {
            Some(w) => Holder::Human(w),
            None => Holder::Agent,
        }
    }

    pub fn private(&self) -> bool {
        self.inner.lock().unwrap().private
    }

    /// Agente conectado o que ha actuado hace poco.
    pub fn active_agent(&self) -> Option<String> {
        let g = self.inner.lock().unwrap();
        // sin permiso todavía no es nadie: ni manda ni se le puede quitar el control
        g.agents.values().filter(|a| !self.ask || g.allowed.contains(&a.name)).max_by_key(|a| a.last).map(|a| a.name.clone()).or_else(|| g.recent.as_ref().filter(|r| r.1.elapsed() < AGENT_RECENT).map(|r| r.0.clone()))
    }

    /// La persona ha tecleado o movido el ratón. Devuelve true si con ello le ha QUITADO el control a un agente (quien
    /// llama debe soltar lo que el agente tuviera pulsado).
    pub fn human_input(&self) -> bool {
        let agent = self.active_agent().is_some();
        let mut g = self.inner.lock().unwrap();
        g.last_human = Some(Instant::now());
        if g.human.is_some() || !agent {
            return false;
        }
        self.take_locked(&mut g, Why::Input);
        drop(g);
        self.changed();
        true
    }

    fn take_locked(&self, g: &mut Inner, why: Why) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        g.human = Some(why);
        // quien estaba actuando puede haber dejado texto a medias en el servidor: que lo vea antes de seguir
        let mut cut: Vec<String> = g.agents.values().filter(|a| a.last.is_some_and(|t| t.elapsed() < CUT)).map(|a| a.name.clone()).collect();
        if let Some((n, _)) = g.recent.as_ref().filter(|r| r.1.elapsed() < CUT) {
            cut.push(n.clone());
        }
        for n in cut {
            if g.must_look.insert(n.clone()) {
                push(g, &n, "cortado a medias: tendrá que mirar la pantalla antes de seguir".into());
            }
        }
        let what = match why {
            Why::Input => "la persona usa el teclado o el ratón: el agente queda en pausa",
            Why::Button => "la persona toma el control",
            Why::Stopped => "la persona PARA al agente",
        };
        push(g, "", what.into());
    }

    /// «Tomar control» o «Parar agente».
    pub fn take(&self, why: Why) {
        let mut g = self.inner.lock().unwrap();
        self.take_locked(&mut g, why);
        drop(g);
        self.changed();
    }

    /// «Devolver control» (sale también del modo privado).
    pub fn give_back(&self) {
        let mut g = self.inner.lock().unwrap();
        g.human = None;
        g.private = false;
        g.last_human = None;
        push(&mut g, "", "la persona devuelve el control".into());
        drop(g);
        self.changed();
    }

    /// Modo privado (contraseñas): el agente no recibe imágenes, no actúa y no se apunta nada.
    pub fn set_private(&self, on: bool) {
        let mut g = self.inner.lock().unwrap();
        if on && g.human.is_none() {
            self.take_locked(&mut g, Why::Button);
        }
        g.private = on;
        drop(g);
        self.changed();
    }

    /// Agentes que esperan permiso.
    pub fn asking(&self) -> Vec<String> {
        self.inner.lock().unwrap().asking.clone()
    }

    /// Respuesta a la petición de permiso. `always` lo recuerda para próximas veces.
    pub fn answer(&self, name: &str, allow: bool, always: bool) {
        let mut g = self.inner.lock().unwrap();
        g.asking.retain(|n| n != name);
        if allow {
            g.denied.remove(name);
            g.allowed.insert(name.to_string());
        } else {
            g.denied.insert(name.to_string());
        }
        push(&mut g, name, if allow { "permitido".into() } else { "denegado".into() });
        drop(g);
        if allow && always {
            let mut all: Vec<String> = crate::config::load(ALLOWED).unwrap_or_default().lines().map(String::from).collect();
            if !all.iter().any(|n| n == name) {
                all.push(name.to_string());
                crate::config::save(ALLOWED, &all.join("\n"));
            }
        }
        self.changed();
    }

    /// Olvida todos los permisos (los de ahora y los guardados).
    pub fn forget_permissions(&self) {
        let mut g = self.inner.lock().unwrap();
        g.allowed.clear();
        g.denied.clear();
        self.epoch.fetch_add(1, Ordering::SeqCst);
        drop(g);
        crate::config::save(ALLOWED, "");
        self.changed();
    }

    /// Lo último que hizo un agente (sin copiar el historial: se llama en cada fotograma).
    pub fn last_agent_action(&self) -> Option<String> {
        self.inner.lock().unwrap().history.iter().rev().find(|h| !h.agent.is_empty()).map(|h| h.what.clone())
    }

    pub fn history(&self) -> Vec<Hist> {
        self.inner.lock().unwrap().history.iter().cloned().collect()
    }

    // ---- lado del agente (servidor del socket)

    pub(crate) fn join(&self, id: u64, name: &str) {
        self.inner.lock().unwrap().agents.insert(id, Agent { name: name.into(), last: None });
        self.changed();
    }

    pub(crate) fn leave(&self, id: u64) {
        let mut g = self.inner.lock().unwrap();
        g.agents.remove(&id);
        if g.lease.is_some_and(|l| l.0 == id) {
            g.lease = None;
        }
        drop(g);
        self.changed();
    }

    pub(crate) fn clients(&self) -> usize {
        self.inner.lock().unwrap().agents.len()
    }

    pub(crate) fn log(&self, name: &str, what: String) {
        let mut g = self.inner.lock().unwrap();
        if !g.private {
            push(&mut g, name, what);
        }
        drop(g);
        self.changed();
    }

    /// Espera a que la persona autorice a `name` (o devuelve el rechazo).
    pub(crate) fn authorize(&self, name: &str, timeout: Duration) -> Result<()> {
        if !self.ask {
            return Ok(());
        }
        let end = Instant::now() + timeout;
        let mut g = self.inner.lock().unwrap();
        loop {
            if g.allowed.contains(name) {
                return Ok(());
            }
            if g.denied.contains(name) {
                return Err(Error::Paused(format!("la persona no ha autorizado a «{name}» en la ventana de RiotKVM")));
            }
            if !g.asking.iter().any(|n| n == name) {
                g.asking.push(name.into());
                drop(g);
                self.changed();
                g = self.inner.lock().unwrap();
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                g.asking.retain(|n| n != name);
                return Err(Error::Paused(format!("nadie ha autorizado a «{name}» en la ventana de RiotKVM ({:.0} s)", timeout.as_secs_f64())));
            }
            g = self.cv.wait_timeout(g, left.min(Duration::from_millis(500))).unwrap().0;
        }
    }

    /// ¿Puede actuar el agente ahora? Devuelve la época con la que sellar la orden. Si otro agente está en ello, espera.
    pub(crate) fn gate(&self, id: u64) -> Result<u64> {
        let end = Instant::now() + LEASE_WAIT;
        let mut g = self.inner.lock().unwrap();
        loop {
            check(&g)?;
            if let Some(a) = g.agents.get(&id).filter(|a| g.must_look.contains(&a.name)) {
                return Err(Error::Paused(format!(
                    "la persona tomó el control mientras «{}» actuaba: puede haber quedado texto a medias en el servidor y lo siguiente se juntaría con él. Mira la pantalla (riotkvm screen / riotkvm.screenshot()), corrige lo que haga falta y sigue; si no hay vídeo, confírmalo con `riotkvm ack` / riotkvm.ack()",
                    a.name
                )));
            }
            let now = Instant::now();
            match g.lease {
                Some((other, last)) if other != id && now - last < LEASE => {
                    if now >= end {
                        return Err(Error::Paused("otro agente está usando el dongle".into()));
                    }
                    g = self.cv.wait_timeout(g, Duration::from_millis(50)).unwrap().0;
                }
                _ => {
                    g.lease = Some((id, now));
                    if let Some(a) = g.agents.get_mut(&id) {
                        a.last = Some(now);
                        let name = a.name.clone();
                        g.recent = Some((name, now));
                    }
                    return Ok(self.epoch.load(Ordering::SeqCst));
                }
            }
        }
    }

    /// El agente ha visto la pantalla (captura) o confirma que sabe cómo está: puede volver a actuar.
    pub(crate) fn seen(&self, name: &str) {
        let mut g = self.inner.lock().unwrap();
        if g.must_look.remove(name) {
            push(&mut g, name, "ha mirado la pantalla: puede seguir".into());
            drop(g);
            self.changed();
        }
    }

    /// ¿Tiene que mirar la pantalla antes de actuar?
    pub(crate) fn must_look(&self, name: &str) -> bool {
        self.inner.lock().unwrap().must_look.contains(name)
    }

    /// ¿Puede el agente ver la pantalla? (sí mientras la persona maneja, salvo en modo privado)
    pub(crate) fn may_look(&self) -> Result<()> {
        if self.private() {
            Err(Error::Paused("modo privado: la persona ha ocultado la pantalla al agente".into()))
        } else {
            Ok(())
        }
    }
}

fn check(g: &Inner) -> Result<()> {
    let m = match g.human {
        Some(Why::Stopped) => "la persona ha PARADO al agente en la ventana de RiotKVM; no sigas hasta que devuelva el control",
        Some(_) => "la persona tiene el control en la ventana de RiotKVM; espera a que lo devuelva",
        None if g.last_human.is_some_and(|t| t.elapsed() < HUMAN_BUSY) => "la persona está usando el teclado o el ratón en la ventana de RiotKVM",
        None => return Ok(()),
    };
    Err(Error::Paused(m.into()))
}

fn push(g: &mut Inner, agent: &str, what: String) {
    if g.history.len() >= HISTORY {
        g.history.pop_front();
    }
    g.history.push_back(Hist { at: SystemTime::now(), agent: agent.into(), what });
}
