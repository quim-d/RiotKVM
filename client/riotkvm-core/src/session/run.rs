//! El bucle del hilo de sesión: (re)conectar, ejecutar cada lote de órdenes en orden, recoger los eventos del
//! transporte y sondear el estado del dongle.

use super::agent::{agent_run, refuse_agent};
use super::jobs::{keys_run, paste_run, repeat_run};
use super::{is_link_error, Cmd, Connector, Event, SessionOpts};
use crate::error::{Error, Result};
use crate::hub::Control;
use crate::input::{Kvm, MouseCoalescer};
use crate::transport::{LinkState, TEvent, Waker};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

pub(super) struct Runner<'a> {
    connect: &'a mut Connector,
    layout: &'a str,
    emit: &'a dyn Fn(Event),
    cancel: &'a AtomicBool,
    opts: SessionOpts,
    kvm: Option<Kvm>,
    co: MouseCoalescer,
    next_retry: Instant,
    next_poll: Instant,
    last_dev_err: Instant,
    attempt: u32,
    need_status: bool,
    /// Leer la luz (y reenviar `led`) tras (re)conectar.
    need_led: bool,
    /// Lo elegido en esta sesión (se reenvía al reconectar).
    led: Option<crate::Led>,
    share: Option<Arc<Control>>,
    /// De los envíos sin espera del agente, hasta que lo pregunte.
    agent_err: Option<Error>,
    /// Hay envíos del agente sin confirmar.
    agent_active: bool,
    /// El transporte avisa (`Cmd::Wake`) cuando tiene eventos o un error: sin él, el BLE se sondeaba cada 40 ms.
    waker: Waker,
    wake_pending: Arc<AtomicBool>,
    /// El transporte actual avisa.
    wakes: bool,
}

impl<'a> Runner<'a> {
    pub(super) fn new(connect: &'a mut Connector, layout: &'a str, wake_tx: Sender<Cmd>, emit: &'a dyn Fn(Event), cancel: &'a AtomicBool, opts: SessionOpts) -> Runner<'a> {
        let wake_pending = Arc::new(AtomicBool::new(false));
        let p = wake_pending.clone();
        let waker: Waker = Arc::new(move || {
            if !p.swap(true, Ordering::AcqRel) {
                let _ = wake_tx.send(Cmd::Wake);
            }
        });
        Runner {
            connect,
            layout,
            emit,
            cancel,
            opts,
            kvm: None,
            co: MouseCoalescer::default(),
            next_retry: Instant::now(),
            next_poll: Instant::now(),
            last_dev_err: Instant::now() - Duration::from_secs(10),
            attempt: 0,
            need_status: true,
            need_led: true,
            led: None,
            share: None,
            agent_err: None,
            agent_active: false,
            waker,
            wake_pending,
            wakes: false,
        }
    }

    pub(super) fn run(mut self, rx: Receiver<Cmd>) {
        loop {
            if self.kvm.is_none() && Instant::now() >= self.next_retry {
                self.try_connect();
            }
            let mut batch = Vec::new();
            match rx.recv_timeout(self.wait()) {
                Ok(c) => {
                    batch.push(c);
                    batch.extend(rx.try_iter());
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            // antes de recoger eventos: lo que llegue a partir de aquí vuelve a avisar
            self.wake_pending.store(false, Ordering::Release);
            batch.retain(|c| !matches!(c, Cmd::Wake));
            if self.step(batch) {
                break;
            }
        }
        if let Some(mut k) = self.kvm {
            let _ = k.release_all();
            let _ = k.flush();
            let _ = k.t.close();
        }
    }

    fn try_connect(&mut self) {
        match (self.connect)().and_then(|t| Kvm::new(t, self.layout)) {
            Ok(mut k) => {
                k.auto_flush = false;
                self.wakes = k.t.set_waker(self.waker.clone());
                match k.t.link_state() {
                    Some(s) => (self.emit)(Event::Link(s)),
                    None => (self.emit)(Event::Link(LinkState::Connected { name: k.t.name().to_string(), mtu: 0 })),
                }
                if !k.t.self_healing() {
                    let _ = k.release_all();
                    let _ = k.flush();
                }
                self.attempt = 0;
                self.need_status = true;
                self.need_led = true;
                self.kvm = Some(k);
                self.next_poll = Instant::now();
            }
            Err(e) => {
                // cada intento se avisa (aunque el motivo sea el mismo): si no, el contador de la ventana se congela
                self.attempt += 1;
                (self.emit)(Event::Link(LinkState::Reconnecting { attempt: self.attempt, reason: e.message().to_string() }));
                self.next_retry = Instant::now() + Duration::from_secs(1);
            }
        }
    }

    /// Cuánto dormir esperando órdenes.
    fn wait(&self) -> Duration {
        let due = if self.kvm.is_some() { self.next_poll } else { self.next_retry };
        let mut wait = due.saturating_duration_since(Instant::now());
        let Some(k) = self.kvm.as_ref().filter(|k| k.t.self_healing()) else { return wait };
        // con el enlace caído `next_poll` no avanza (solo se sondea con enlace): sin esto, `wait` es 0 y el hilo gira sin
        // parar (100 % de un núcleo mientras no hay dongle)
        let down = !k.t.link_state().map(|s| s.is_connected()).unwrap_or(true);
        if self.wakes {
            if down {
                wait = Duration::from_secs(1); // el cambio de enlace llega como aviso
            }
        } else {
            wait = wait.min(Duration::from_millis(40)); // eventos del transporte (estado de enlace, EVT)
            if wait.is_zero() && down {
                wait = Duration::from_millis(40);
            }
        }
        wait
    }

    /// Un lote de órdenes (puede estar vacío: toca sondear o recoger eventos). `true` = terminar.
    fn step(&mut self, batch: Vec<Cmd>) -> bool {
        let quit = batch.iter().any(|c| matches!(c, Cmd::Quit));
        // la última `SetOpts` del lote queda vigente aunque no haya enlace (o se corte a mitad de lote)
        let last_opts = batch.iter().rev().find_map(|c| if let Cmd::SetOpts(o) = c { Some(*o) } else { None });
        // la luz elegida sin enlace (o con el enlace caído) no se pierde: se envía al (re)conectar
        if let Some(l) = batch.iter().rev().find_map(|c| if let Cmd::SetLed(l) = c { Some(*l) } else { None }) {
            self.led = Some(l);
        }
        if let Some(s) = batch.iter().rev().find_map(|c| if let Cmd::Share(s) = c { Some(s.clone()) } else { None }) {
            self.share = Some(s);
        }
        // la persona manda: su primera tecla deja sin efecto lo que el agente tenga en cola y suelta lo que pulsara
        if self.share.as_ref().is_some_and(|s| batch.iter().any(Cmd::is_human) && s.human_input()) {
            if let Some(k) = self.kvm.as_mut() {
                let _ = k.release_all();
            }
        }
        let failure = match self.kvm.take() {
            Some(mut k) => {
                let f = self.serve(&mut k, batch);
                self.kvm = Some(k);
                f
            }
            None => {
                // sin conexión la entrada se descarta (no se acumula para reproducirla luego)
                self.co = MouseCoalescer::default();
                refuse_agent(batch, &mut self.agent_err, &mut self.agent_active);
                None
            }
        };
        if let Some(o) = last_opts {
            self.opts = o;
        }
        if let Some(e) = failure {
            if let Some(mut k) = self.kvm.take() {
                let _ = k.t.close();
            }
            self.co = MouseCoalescer::default();
            self.attempt += 1;
            (self.emit)(Event::Link(LinkState::Reconnecting { attempt: self.attempt, reason: e.message().to_string() }));
            self.next_retry = Instant::now() + Duration::from_millis(500);
        }
        quit
    }

    /// Con transporte: ejecuta el lote, recoge eventos, relee INFO tras conectar y sondea. Devuelve el fallo de enlace
    /// que obliga a abrir otro transporte (serie; el BLE se recupera solo).
    fn serve(&mut self, k: &mut Kvm, batch: Vec<Cmd>) -> Option<Error> {
        let healing = k.t.self_healing();
        let up = k.t.link_state().map(|s| s.is_connected()).unwrap_or(true);
        let mut failure = None;
        if up {
            failure = self.exec_batch(k, batch, healing);
        } else {
            self.co = MouseCoalescer::default(); // enlace caído: la entrada no se acumula
            refuse_agent(batch, &mut self.agent_err, &mut self.agent_active);
        }
        self.transport_events(k);
        if failure.is_none() && self.need_led && up {
            failure = self.read_info(k, healing);
        }
        if failure.is_none() && Instant::now() >= self.next_poll && up {
            failure = self.poll_status(k, healing);
        }
        failure
    }

    /// Error de una orden: aviso de función no admitida, fallo de enlace o error del dongle (como mucho uno cada 0,5 s).
    fn report(&mut self, e: Error, healing: bool) -> Option<Error> {
        if e.message() == crate::led::UNSUPPORTED {
            (self.emit)(Event::Led(None));
        }
        if e.message() == crate::name::UNSUPPORTED {
            (self.emit)(Event::Name(None));
        }
        if is_link_error(&e) {
            // BLE: el transporte se reconecta solo; el estado llega por eventos de enlace
            return (!healing).then_some(e);
        }
        if self.last_dev_err.elapsed() > Duration::from_millis(500) {
            self.last_dev_err = Instant::now();
            (self.emit)(Event::DeviceError(e.message().to_string()));
        }
        None
    }

    fn exec_batch(&mut self, k: &mut Kvm, batch: Vec<Cmd>, healing: bool) -> Option<Error> {
        for c in batch {
            if matches!(c, Cmd::Quit) {
                continue;
            }
            if let Err(e) = self.exec(k, c) {
                if let Some(f) = self.report(e, healing) {
                    return Some(f);
                }
            }
        }
        if let Err(e) = self.co.flush_into(k).and_then(|_| if healing { k.t.poll_error() } else { k.flush() }) {
            if self.agent_active {
                self.agent_err.get_or_insert(e.clone());
            }
            return self.report(e, healing);
        }
        None
    }

    /// Una orden, en su sitio de la cola (lo que no es movimiento vacía antes el movimiento acumulado).
    fn exec(&mut self, k: &mut Kvm, c: Cmd) -> Result<()> {
        let emit = self.emit;
        let co = &mut self.co;
        match c {
            Cmd::Share(_) => Ok(()),
            Cmd::Agent(a) => {
                let r = co.flush_into(k);
                agent_run(k, a, &mut self.agent_err, &mut self.agent_active);
                r
            }
            Cmd::Paste(job) => co.flush_into(k).and_then(|_| paste_run(k, job, self.cancel, emit)),
            Cmd::Keys(s) | Cmd::Combo(s) => co.flush_into(k).and_then(|_| keys_run(k, &s, emit)),
            Cmd::Repeat { combo, interval_ms, secs } => co.flush_into(k).and_then(|_| repeat_run(k, &combo, interval_ms, secs, self.cancel, emit)),
            Cmd::SetOpts(o) => co.flush_into(k).and_then(|_| switch_opts(k, &mut self.opts, o)),
            Cmd::SetLed(l) => co.flush_into(k).and_then(|_| k.raw(&l.cmd())).map(|_| emit(Event::Led(Some(l)))),
            Cmd::SetName(n) => co.flush_into(k).and_then(|_| k.set_name(&n)).map(|n| emit(Event::Name(Some(n)))),
            Cmd::Owners => {
                emit(Event::Owners(co.flush_into(k).and_then(|_| k.owners()).map_err(|e| e.message().to_string())));
                Ok(())
            }
            Cmd::ForgetOwner(slot) => {
                let me = slot == 0xFF;
                let r = co
                    .flush_into(k)
                    .and_then(|_| k.raw(&if me { "forget me".into() } else { format!("forget {slot}") }))
                    .and_then(|_| if me { k.t.flush() } else { k.t.confirm().map(|_| ()) });
                match r {
                    // tras liberarse a sí mismo el dongle corta: no hay lista que leer
                    Ok(()) if !me => emit(Event::Owners(k.owners().map_err(|e| e.message().to_string()))),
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
                .map(|_| self.next_poll = Instant::now()),
            other => apply(k, co, other, self.opts),
        }
    }

    /// Eventos del transporte (estado del enlace, STATUS empujado, RTT, seguridad, emparejado).
    fn transport_events(&mut self, k: &mut Kvm) {
        for ev in k.t.poll_events() {
            match ev {
                TEvent::Link(s) => {
                    if s.is_connected() {
                        self.need_status = true;
                        self.need_led = true;
                        self.next_poll = Instant::now();
                    }
                    (self.emit)(Event::Link(s));
                }
                TEvent::StatusLine(l) => {
                    if let Some(e) = status_event(&l) {
                        (self.emit)(e);
                    }
                }
                TEvent::Rtt(us) => (self.emit)(Event::Rtt(us)),
                TEvent::Security(i) => (self.emit)(Event::Security(i)),
                TEvent::Paired(r) => (self.emit)(Event::Paired(r)),
            }
        }
    }

    /// Tras (re)conectar: reenvía la luz elegida en la sesión (el dongle la guarda, pero pudo cambiarla otro cliente) y
    /// lee luz, nombre y versión de `info`.
    fn read_info(&mut self, k: &mut Kvm, healing: bool) -> Option<Error> {
        self.need_led = false;
        let sent = self.led.is_some_and(|l| k.raw(&l.cmd()).is_ok());
        match k.info() {
            Ok(r) => {
                let cur = crate::Led::from_info_reply(&r);
                // BLE: INFO puede leerse antes de que el dongle procese SET_LED; vale lo enviado si lo admite
                (self.emit)(Event::Led(if sent && cur.is_some() { self.led } else { cur }));
                (self.emit)(Event::Name(crate::name::renameable(&r)));
                (self.emit)(Event::Firmware(crate::FwVersion::from_info_reply(&r)));
                None
            }
            Err(e) if is_link_error(&e) && !healing => Some(e),
            Err(_) => None,
        }
    }

    /// Sondeo de cada segundo. BLE: ping con secuencia (RTT) y, tras (re)conectar, una lectura de estado. Serie: `status`
    /// (y su tiempo como RTT).
    fn poll_status(&mut self, k: &mut Kvm, healing: bool) -> Option<Error> {
        self.next_poll = Instant::now() + Duration::from_secs(1);
        if healing {
            let _ = k.t.ping_nowait(); // sin esperar el pong: el RTT llega como evento y la entrada no se frena
            if self.need_status {
                if let Some(e) = k.raw(&crate::protocol::status()).ok().and_then(|m| status_event(&m)) {
                    (self.emit)(e);
                    self.need_status = false;
                }
            }
            return None;
        }
        let t = Instant::now();
        match k.raw(&crate::protocol::status()) {
            Ok(line) => {
                if let Some(e) = status_event(&line) {
                    (self.emit)(e);
                }
                (self.emit)(Event::Rtt(t.elapsed().as_micros() as u64));
                None
            }
            Err(e) if is_link_error(&e) => Some(e),
            Err(_) => None,
        }
    }
}
