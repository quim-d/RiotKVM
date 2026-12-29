use super::*;
use crate::session::{Cmd, Session, SessionOpts};
use crate::{Kvm, MockTransport, Transport};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

struct FakeScreen;
impl Screen for FakeScreen {
    fn shot(&self, o: &ShotOpts) -> Result<Shot> {
        Ok(Shot { mime: "image/jpeg".into(), data: vec![7, b'\n', 9], size: (o.max_width, 1), source: (1920, 1080), seq: 3, age_ms: 5, desc: "prueba".into(), black: false })
    }
    fn wait(&self, o: &WaitOpts, _c: &dyn Fn() -> bool) -> Result<bool> {
        Ok(o.change)
    }
}

/// Directorio corto: la ruta de un socket Unix no puede pasar de ~100 bytes.
fn dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rk-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// Ventana simulada (sesión + mock) compartida por el socket.
struct Gui {
    session: Session,
    control: Arc<Control>,
    h: crate::MockHandle,
    dir: PathBuf,
    _srv: Server,
}

fn gui(tag: &str, ask: bool) -> Gui {
    let (_, h) = MockTransport::with_handle();
    let h2 = h.clone();
    let session = Session::spawn_with(Box::new(move || Ok(Box::new(MockTransport::sharing(&h2).with_echo(|l| {
        if l.starts_with("ma 777 ") {
            std::thread::sleep(Duration::from_millis(300)); // orden lenta
        }
    })) as Box<dyn Transport>)), "es", None, SessionOpts { abs_buttons_via_rel: true }).unwrap();
    let control = Control::new(ask);
    let dir = dir(tag);
    let host = SessionHost::new(session.tx.clone(), control.clone());
    let srv = serve(Some(&dir), Arc::new(host), Arc::new(FakeScreen), control.clone()).unwrap().expect("libre");
    Gui { session, control, h, dir, _srv: srv }
}

impl Gui {
    fn client(&self, name: &str) -> HubTransport {
        connect(Some(&self.dir), &Who { name: name.into() }).unwrap().expect("hay servidor")
    }
    fn kvm(&self, name: &str) -> Kvm {
        let mut t = self.client(name);
        t.open(Duration::from_secs(5)).unwrap();
        let mut k = Kvm::new(Box::new(t), "es").unwrap();
        k.set_sleep(|_| {});
        k
    }
    fn sent(&self) -> Vec<String> {
        self.h.lock().sent.clone()
    }
}

fn until(mut f: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < Duration::from_secs(10), "no ocurre");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn el_agente_teclea_por_la_ventana_y_queda_en_el_historial_sin_el_texto() {
    let g = gui("hist", false);
    let mut k = g.kvm("Claude");
    k.type_text("secreto", 0.0).unwrap();
    assert_eq!(g.sent().iter().filter(|l| l.starts_with("kd")).count(), 7);
    let hist: Vec<String> = g.control.history().iter().map(|h| format!("{}: {}", h.agent, h.what)).collect();
    assert!(hist.iter().any(|h| h == "Claude: escribir 7 caracteres"), "{hist:?}");
    assert!(!hist.iter().any(|h| h.contains("secreto")));
    // y la respuesta de una orden con espera vuelve al cliente
    assert_eq!(k.status().unwrap()["hidready"], true);
}

#[test]
fn la_persona_quita_el_control_con_solo_teclear() {
    let g = gui("take", false);
    let mut k = g.kvm("Claude");
    k.key_down(0xE0).unwrap(); // el agente deja Ctrl pulsado
    k.t.confirm().unwrap();
    g.session.send(Cmd::Key { usage: 4, down: true });
    until(|| g.sent().iter().any(|l| l == "kd 0x04"));
    let sent = g.sent();
    let (rel, key) = (sent.iter().position(|l| l == "kall").expect("suelta lo del agente"), sent.iter().position(|l| l == "kd 0x04").unwrap());
    assert!(rel < key, "{sent:?}");
    assert_eq!(g.control.holder(), Holder::Human(Why::Input));
    let n = g.sent().len();
    let e = k.type_text("no debe salir", 0.0).unwrap_err();
    assert_eq!(e.exit_code(), 6, "{e}");
    assert_eq!(g.sent().len(), n);
    assert!(k.status().is_ok(), "leer el estado no es actuar");
    g.control.give_back();
    // lo cortó a medias: hasta que no mire la pantalla no sigue (#3)
    assert_eq!(k.type_text("a", 0.0).unwrap_err().exit_code(), 6);
    g.client("Claude").ack().unwrap();
    k.type_text("a", 0.0).unwrap();
}

#[test]
fn tras_un_corte_el_agente_mira_la_pantalla_antes_de_seguir() {
    let g = gui("cut", false);
    let mut k = g.kvm("Claude");
    k.type_text("echo uno", 0.0).unwrap();
    g.control.take(Why::Button);
    let e = k.type_text("x", 0.0).unwrap_err();
    assert!(e.message().contains("persona tiene el control"), "{e}");
    g.control.give_back();
    let n = g.sent().len();
    let e = k.type_text("rm -rf tmp\n", 0.0).unwrap_err();
    assert_eq!(e.exit_code(), 6, "{e}");
    assert!(e.message().contains("texto a medias"), "{e}");
    assert_eq!(g.sent().len(), n, "no ha salido nada");
    let mut eyes = g.client("Claude");
    assert_eq!(eyes.state().unwrap()["mustLook"], true);
    eyes.shot(&ShotOpts::default()).unwrap(); // mirar la pantalla lo desbloquea
    assert_eq!(eyes.state().unwrap()["mustLook"], false);
    k.type_text("echo dos", 0.0).unwrap();
    // un agente que no estaba actuando no queda bloqueado
    let mut other = g.kvm("Otro");
    g.control.take(Why::Button);
    assert!(g.control.must_look("Claude"), "Claude sí estaba actuando");
    g.control.give_back();
    other.type_text("b", 0.0).unwrap();
}

#[test]
fn parar_al_agente_descarta_lo_que_tenia_en_cola() {
    let g = gui("stop", false);
    let mut t = g.client("Claude");
    t.open(Duration::from_secs(5)).unwrap();
    // la sesión está ocupada 300 ms: lo del agente se queda en cola
    g.session.send(Cmd::MouseAbs { x: 777, y: 1 });
    std::thread::sleep(Duration::from_millis(60));
    g.control.give_back(); // el movimiento era de la persona
    for _ in 0..20 {
        t.send("kd 0x05", false).unwrap();
    }
    t.annotate("fin");
    let _ = t.state(); // el servidor ya lo ha leído todo
    g.control.take(Why::Stopped);
    let e = t.confirm().unwrap_err();
    assert!(matches!(e, Error::Paused(_)), "{e:?}");
    assert!(!g.sent().iter().any(|l| l == "kd 0x05"), "{:?}", g.sent());
}

#[test]
fn modo_privado_ni_imagenes_ni_historial() {
    let g = gui("priv", false);
    let mut t = g.client("Claude");
    let s = t.shot(&ShotOpts { max_width: 640, ..Default::default() }).unwrap();
    assert_eq!((s.data.as_slice(), s.size, s.age_ms), (&[7, b'\n', 9][..], (640, 1), 5));
    assert!(t.wait_screen(&WaitOpts { change: true, timeout: 1.0, quiet: 1.0 }).unwrap());
    g.control.set_private(true);
    let n = g.control.history().len();
    assert_eq!(t.shot(&ShotOpts::default()).unwrap_err().exit_code(), 6);
    t.annotate("algo");
    assert_eq!(t.send("kd 4", true).unwrap_err().exit_code(), 6);
    assert_eq!(g.control.history().len(), n);
    g.control.give_back();
    assert!(t.shot(&ShotOpts::default()).is_ok());
}

#[test]
fn cada_agente_necesita_permiso() {
    let g = gui("auth", true);
    let (ca, cb) = (g.client("rk-prueba-A"), g.client("rk-prueba-B"));
    let ask = |mut t: HubTransport| std::thread::spawn(move || t.open(Duration::from_secs(5)).map(|_| ()));
    let (a, b) = (ask(ca), ask(cb));
    until(|| g.control.asking().len() == 2);
    assert_eq!(g.control.active_agent(), None, "sin permiso no manda nadie");
    g.control.answer("rk-prueba-A", true, false);
    g.control.answer("rk-prueba-B", false, false);
    a.join().unwrap().unwrap();
    assert_eq!(b.join().unwrap().unwrap_err().exit_code(), 6);
}

#[test]
fn al_irse_el_agente_se_suelta_lo_pulsado_y_un_solo_dueno() {
    let g = gui("bye", false);
    let mut t = g.client("Claude");
    t.open(Duration::from_secs(5)).unwrap();
    t.send("kd 0xE1", false).unwrap();
    t.confirm().unwrap();
    drop(t);
    until(|| g.sent().iter().any(|l| l == "kall"));
    let other = Control::new(false);
    assert!(serve(Some(&g.dir), Arc::new(SessionHost::new(g.session.tx.clone(), other.clone())), Arc::new(FakeScreen), other).unwrap().is_none());
}

#[test]
fn el_error_del_dongle_llega_al_agente_con_su_tipo() {
    let g = gui("err", false);
    let mut k = g.kvm("Claude");
    g.h.lock().fail_next = Some("err busy".into());
    let e = k.type_text("hola", 0.0).unwrap_err();
    assert!(matches!(e, Error::Device(_)) && e.message().contains("busy"), "{e:?}");
}

#[test]
fn sin_nadie_compartiendo_no_hay_conexion() {
    assert!(connect(Some(&dir("none")), &Who { name: "x".into() }).unwrap().is_none());
}
