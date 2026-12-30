//! Pruebas de la sesión (con transportes simulados).

use super::*;
use std::time::Instant;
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
