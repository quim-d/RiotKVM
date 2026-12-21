//! Regresiones de los fallos vistos controlando un PC real: pérdidas con `err busy`, textos a medias, envíos que daban
//! `ok` sin haber llegado y macros que empezaban a ejecutarse con errores.

use riotkvm_core::ble_v1::{self, sim::Sim};
use riotkvm_core::script::{run_script, validate_script, Context};
use riotkvm_core::transport::ble::{mockble::MockDongle, BleOptions, MAX_REPORTS_PER_WRITE};
use riotkvm_core::transport::select::ble_sim;
use riotkvm_core::transport::{Confirm, Transport};
use riotkvm_core::{Error, Kvm, MockTransport};

fn sim_kvm() -> (Kvm, Sim, MockDongle) {
    let (t, sim, link) = ble_sim(BleOptions::default());
    let mut k = Kvm::new(Box::new(t), "es").unwrap();
    k.set_sleep(|_| {});
    (k, sim, link)
}

fn typed(sim: &Sim) -> usize {
    sim.state().log.iter().filter(|(op, p)| *op == ble_v1::KEY_DOWN && p[0] < 0xE0).count()
}

/// 2: una escritura no lleva más teclas de las que caben en la cola del firmware antiguo (32 informes).
#[test]
fn una_escritura_nunca_desborda_la_cola_del_dongle() {
    let (mut k, sim, link) = sim_kvm();
    let text = "(echo list disk & echo list volume) > x:\\l.txt & cls & diskpart /s x:\\l.txt";
    k.type_text(text, 0.0).unwrap();
    assert_eq!(typed(&sim), text.chars().count());
    for w in link.writes() {
        let keys = ble_v1::split_records(&w).0.iter().filter(|(op, _)| matches!(*op, ble_v1::KEY_DOWN | ble_v1::KEY_UP)).count();
        assert!(keys <= MAX_REPORTS_PER_WRITE, "{keys} informes en una escritura");
    }
}

/// 2, 3 y 5: un `busy` para el texto, dice por dónde iba y no pulsa el Enter que iba detrás.
#[test]
fn busy_para_el_texto_dice_la_posicion_y_no_envia_el_enter() {
    let (mut k, sim, _l) = sim_kvm();
    k.type_text("0123456789abcdef", 0.0).unwrap();
    sim.0.lock().unwrap().busy = 1;
    let e = k.type_text(&format!("{}\n", "a".repeat(40)), 0.0).unwrap_err();
    assert!(matches!(e, Error::Device(_)), "{e:?}");
    assert!(e.message().contains("busy") && e.message().contains("Confirmados 0 de 41"), "{e}");
    assert!(!sim.state().log.iter().any(|(op, p)| *op == ble_v1::KEY_DOWN && p[0] == 0x28), "se envió el Enter");
    assert!(sim.state().keys.is_empty(), "queda algo pulsado");
}

#[test]
fn reanudar_un_texto() {
    let (mut k, sim, _l) = sim_kvm();
    let t = k.type_from("hola mundo", 0.0, 5).unwrap();
    assert_eq!((t.chars, t.confirm), (5, Confirm::Host));
    assert_eq!(typed(&sim), 5);
    assert_eq!(k.type_from("abc", 0.0, 4).unwrap_err().exit_code(), 2);
}

/// 15: `confirm` distingue lo que ha recogido el PC de lo que solo tiene el dongle.
#[test]
fn confirmacion_segun_el_firmware() {
    let (mut k, sim, _l) = sim_kvm();
    k.key_down(4).unwrap();
    assert_eq!(k.t.confirm().unwrap(), Confirm::Host);

    let (mut t, sim2, link) = ble_sim(BleOptions::default());
    sim2.0.lock().unwrap().sync = false; // firmware 1.3.0
    link.drop_link("reconexión para releer INFO");
    let t0 = std::time::Instant::now();
    while link.connects() < 2 || !t.link_state().unwrap().is_connected() {
        assert!(t0.elapsed().as_secs() < 20);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    t.send("kd 4", false).unwrap();
    assert_eq!(t.confirm().unwrap(), Confirm::Dongle);

    sim.set_flags(0b0001_0000); // PC apagado
    assert!(k.type_text("a", 0.0).unwrap_err().message().contains("nohost"));
}

/// 4 y 5: si el enlace se corta con entrada sin confirmar, no se da por buena aunque se reconecte solo.
#[test]
fn un_corte_con_teclas_sin_confirmar_da_error() {
    let (mut t, _sim, link) = ble_sim(BleOptions::default());
    t.send("kd 4", false).unwrap();
    t.flush().unwrap();
    link.drop_link("fuera de alcance");
    let t0 = std::time::Instant::now();
    while link.connects() < 2 || !t.link_state().unwrap().is_connected() {
        assert!(t0.elapsed().as_secs() < 20);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(matches!(t.confirm(), Err(Error::Transport(_))));
    t.send("ku 4", false).unwrap();
    t.confirm().unwrap(); // y el aviso sale una sola vez
}

/// 8: `type` del firmware solo pulsa Enter donde lo pide el texto, y valida igual por serie y por BLE.
#[test]
fn type_fw_sin_enter_y_con_la_misma_validacion() {
    let (t, h) = MockTransport::with_handle();
    let mut k = Kvm::new(Box::new(t), "es").unwrap();
    k.type_text_firmware("ab").unwrap();
    assert_eq!(h.lock().sent, ["type ab"]);
    k.type_text_firmware("").unwrap();
    assert_eq!(h.lock().sent.len(), 1);
    assert_eq!(k.type_text_firmware("añb").unwrap_err().exit_code(), 2);
    let (mut b, _s, _l) = sim_kvm();
    assert_eq!(b.type_text_firmware("añb").unwrap_err().exit_code(), 2);
}

/// 9, 12 y 13: la macro se valida entera; tiempos y coordenadas imposibles son errores de uso.
#[test]
fn la_macro_se_valida_entera_antes_de_enviar() {
    let (t, h) = MockTransport::with_handle();
    let mut k = Kvm::new(Box::new(t), "es").unwrap();
    k.set_sleep(|_| {});
    let mut ctx = Context::new(&mut k);
    ctx.screen = Some((1920, 1080));
    for (bad, what) in [
        ("type a\nsleep 1\nzzz", "línea 3"),
        ("type a\ntype 漢", "línea 2"),
        ("type a\nsleep 1e30", "tiempo válido"),
        ("sleep nan", "tiempo válido"),
        ("sleep -1", "tiempo válido"),
        ("move 5000 5000", "fuera de la pantalla"),
        ("move -1 0", "fuera de la pantalla"),
    ] {
        let e = validate_script(&ctx, bad).unwrap_err();
        assert!(e.exit_code() == 2 && e.message().contains(what), "{bad:?}: {e}");
    }
    assert!(validate_script(&ctx, "zzz").unwrap_err().message().contains("keydown"), "lista las órdenes válidas");
    assert!(h.lock().sent.is_empty());
    validate_script(&ctx, "raw rep\nmouse 1919 1079\ndelay 0.1\ntarget linux\nclick").unwrap();
    run_script(&mut ctx, "target linux\nmove 0 0\nclick", None).unwrap();
    assert!(h.lock().sent.iter().any(|l| l == "mbr 1") && !h.lock().sent.iter().any(|l| l == "mba 1"));
}

/// 10: por BLE también hay registro de tiempos.
#[test]
fn traza_por_ble() {
    let (mut k, _s, _l) = sim_kvm();
    k.type_text("hola", 0.0).unwrap();
    let tr = k.t.trace().expect("traza");
    assert_eq!(tr.summary().count, 8);
    assert!(tr.to_csv().contains("kd 0x0B"));
}
