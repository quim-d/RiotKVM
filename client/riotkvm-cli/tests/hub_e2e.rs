//! El servicio en segundo plano con el binario de verdad y el dongle BLE simulado (sin hardware).

use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn cmd(state: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_riotkvm"));
    c.args(args).stdin(Stdio::null()).env("RIOTKVM_STATE_DIR", state).env("RIOTKVM_PORT", "ble-mock").env("RIOTKVM_SHARE_MOCK", "1").env("RIOTKVM_VIDEO", "pattern").env("RIOTKVM_DAEMON_IDLE", "30");
    for v in ["RIOTKVM_DIRECT", "DKVM_DIRECT", "RIOTKVM_ABS_BUTTONS", "RIOTKVM_LAYOUT"] {
        c.env_remove(v);
    }
    c
}

/// Pase lo que pase, el servicio de la prueba no se queda en marcha.
struct Stop<'a>(&'a Path);
impl Drop for Stop<'_> {
    fn drop(&mut self) {
        let _ = cmd(self.0, &["daemon", "stop"]).output();
    }
}

fn run(state: &Path, args: &[&str]) -> (Output, Value) {
    let mut a = vec!["--json"];
    a.extend_from_slice(args);
    let o = cmd(state, &a).output().unwrap();
    let v = serde_json::from_slice(&o.stdout).unwrap_or(Value::Null);
    (o, v)
}

#[test]
fn el_servicio_arranca_solo_se_reutiliza_y_da_capturas() {
    let tmp = tempfile::Builder::new().prefix("rk").tempdir().unwrap();
    let st = tmp.path();
    let _stop = Stop(st);
    assert_eq!(run(st, &["daemon", "status"]).1["running"], false);

    // la salida se lee por tuberías: si el servicio las heredara, esto no volvería hasta que terminase
    let t0 = Instant::now();
    let (o, v) = run(st, &["type", "--delay", "0", "hola", "--enter"]);
    assert_eq!(o.status.code(), Some(0), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert_eq!((v["typed"].as_i64(), v["confirmedBy"].as_str()), (Some(5), Some("pc")));
    assert!(t0.elapsed() < Duration::from_secs(20));

    let s = run(st, &["daemon", "status"]).1;
    assert_eq!((s["running"].as_bool(), s["host"].as_str(), s["control"].as_str()), (Some(true), Some("daemon"), Some("agent")));
    assert_eq!(run(st, &["key", "ctrl+c"]).0.status.code(), Some(0));
    assert_eq!(run(st, &["daemon", "status"]).1["pid"], s["pid"], "el mismo servicio");

    // un error del dongle llega con su código
    assert_eq!(run(st, &["raw", "zzz"]).0.status.code().map(|c| c != 0), Some(true));

    let img = st.join("p.png");
    let (o, v) = run(st, &["screen", "-o", img.to_str().unwrap(), "--max-width", "320"]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(v["width"], 320);
    assert!(v["ageMs"].as_u64().unwrap() < 5000);
    assert_eq!(&std::fs::read(&img).unwrap()[1..4], b"PNG");

    assert_eq!(run(st, &["daemon", "stop"]).1["stopped"], true);
    assert_eq!(run(st, &["daemon", "status"]).1["running"], false);
}
