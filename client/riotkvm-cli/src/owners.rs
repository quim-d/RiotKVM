//! `riotkvm dongles`, `pair`, `forget` y `owners`: propietarios y emparejamiento (docs/PROPIEDAD.md).

use super::{put, App};
use riotkvm_core::dongles::{self, Standing, Store};
use riotkvm_core::sec;
use riotkvm_core::transport::ble::{BleCtl, BleOptions, BleTransport};
use riotkvm_core::transport::select::{self, Choice};
use riotkvm_core::transport::{LinkState, TEvent, Transport};
use riotkvm_core::{Error, Result};
use serde_json::json;
use std::time::{Duration, Instant};

/// Control BLE de la CLI: el almacén del directorio de estado; con `-p ble-mock`, uno en memoria con el dongle simulado.
fn ctl_for(app: &App, name: Option<&str>) -> std::sync::Arc<BleCtl> {
    let store = if app.choice() == Choice::BleMock { Store::memory() } else { Store::open() };
    match name {
        Some(n) => BleCtl::named(store.shared(), n),
        None => BleCtl::new(store.shared()),
    }
}

fn label(st: Standing) -> &'static str {
    st.name()
}

pub fn dongles(app: &mut App, secs: f64) -> Result<i32> {
    let choice = app.choice();
    let ctl = ctl_for(app, None);
    if choice == Choice::BleMock {
        select::paired_sim(&ctl); // el simulado arranca emparejado con este cliente
    }
    let seen = select::scan_dongles(&choice, &ctl, Duration::from_secs_f64(secs))?;
    let store = ctl.keyring.lock().unwrap().clone();
    let shared = app.in_use();
    let mut rows = Vec::new();
    for d in seen.iter().filter(|d| d.ours) {
        let st = dongles::standing(d.adv.as_ref(), &store, None);
        let id = d.adv.map(|a| sec::hex(&a.dongle_id));
        let name = id.as_deref().and_then(|i| store.get(i)).map(|e| e.name.clone()).or_else(|| d.name.clone()).unwrap_or_default();
        // «en uso» con la ventana o el servicio abiertos es, casi seguro, este mismo equipo
        let state = match (st, &shared) {
            (Standing::InUse, Some(who)) => format!("en uso (¿{who}?)"),
            _ => label(st).to_string(),
        };
        rows.push(json!({ "name": name, "id": id, "rssi": d.rssi, "state": st, "label": state, "sys": d.id }));
    }
    let unseen: Vec<_> = store.list().into_iter().filter(|(id, _)| !rows.iter().any(|r| r["id"].as_str() == Some(id))).map(|(id, e)| json!({ "name": e.name, "id": id, "paired_at": e.paired_at })).collect();
    if app.cli.json {
        app.emit(json!({ "dongles": rows, "paired_not_seen": unseen }), None);
    } else {
        if rows.is_empty() {
            put(&app.env.stderr, &format!("({})", dongles::MSG_NONE));
        }
        for r in &rows {
            let rssi = r["rssi"].as_i64().map(|x| format!("{x} dBm")).unwrap_or_else(|| "?".into());
            put(&app.env.stdout, &format!("{:<20} {:<16} {:>8}  {}", r["name"].as_str().unwrap_or(""), r["id"].as_str().unwrap_or("-"), rssi, r["label"].as_str().unwrap_or("")));
        }
        for u in &unseen {
            put(&app.env.stdout, &format!("{:<20} {:<16} {:>8}  emparejado, no se ve", u["name"].as_str().unwrap_or(""), u["id"].as_str().unwrap_or(""), "-"));
        }
    }
    Ok(if rows.is_empty() { 3 } else { 0 })
}

pub fn pair(app: &mut App, dongle: Option<&str>, name: Option<&str>, timeout: f64) -> Result<i32> {
    let choice = app.choice();
    let ctl = ctl_for(app, name);
    if let Choice::Serial(port) = &choice {
        return pair_cdc(app, port.as_deref(), &ctl);
    }
    if choice == Choice::Mock {
        return Err(Error::Usage("emparejar es por BLE (-p ble) o por cable (-p COMx)".into()));
    }
    let target = dongle.map(|d| d.to_ascii_lowercase()).unwrap_or_else(|| "*".into());
    ctl.pair(&target);
    put(&app.env.stderr, "riotkvm: buscando un dongle en emparejamiento (uno nuevo lo está siempre; si ya tiene propietarios, mantén BOOT 2,5 s)...");
    let mut t: BleTransport = if choice == Choice::BleMock {
        let sim = riotkvm_core::ble_v1::sim::Sim::secure();
        BleTransport::spawn(select::sim_link(&sim).connector(), Box::new(riotkvm_core::ble_v1::BleV1::new()), BleOptions { ctl: ctl.clone(), ..BleOptions::default() })
    } else {
        select::spawn_ble_with(BleOptions { ctl: ctl.clone(), ..BleOptions::default() })?
    };
    let t0 = Instant::now();
    let mut last = String::new();
    let r = loop {
        for e in t.poll_events() {
            if let TEvent::Paired(r) = e {
                break_with(&mut t);
                return finish(app, &ctl, r);
            }
        }
        if let Some(LinkState::Reconnecting { reason, .. }) = t.link_state() {
            if reason != last {
                last = reason.clone();
                if reason.starts_with('[') {
                    put(&app.env.stderr, &format!("riotkvm: {reason}"));
                }
            }
        }
        if t0.elapsed() >= Duration::from_secs_f64(timeout) {
            break Err(Error::DeviceNotFound(if last.is_empty() { "no se ha emparejado ningún dongle a tiempo".into() } else { format!("no se ha emparejado a tiempo: {last}") }));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    break_with(&mut t);
    r
}

fn break_with(t: &mut BleTransport) {
    let _ = t.close();
}

fn finish(app: &mut App, ctl: &BleCtl, r: std::result::Result<String, String>) -> Result<i32> {
    match r {
        Ok(id) => {
            let name = ctl.keyring.lock().unwrap().get(&id).map(|e| e.name.clone()).unwrap_or_default();
            app.emit(json!({ "paired": id, "name": name, "as": ctl.host_name }), Some(format!("emparejado: {name} ({id}) como «{}»", ctl.host_name)));
            Ok(0)
        }
        Err(e) => Err(if e.starts_with("[no-propietario]") { Error::DeviceNotFound(e) } else { Error::Device(e) }),
    }
}

/// Por cable no hace falta BOOT: `pair <client_id> <pub_c> <nombre>` -> `pair=<pub_d> id=<dongle_id>`.
fn pair_cdc(app: &mut App, port: Option<&str>, ctl: &BleCtl) -> Result<i32> {
    let mut t = riotkvm_core::SerialTransport::open(port)?;
    let private: [u8; 32] = sec::random();
    let cid = ctl.keyring.lock().unwrap().client_id;
    let reply = t.send(&format!("pair {} {} {}", sec::hex(&cid), sec::hex(&sec::public_key(&private)), ctl.host_name), true)?.unwrap_or_default();
    let _ = t.close();
    let field = |k: &str| reply.split_whitespace().find_map(|w| w.strip_prefix(k)).map(String::from);
    let (Some(pub_d), Some(id)) = (field("pair=").and_then(|h| sec::unhex(&h)).and_then(|v| <[u8; 32]>::try_from(v).ok()), field("id=").and_then(|h| sec::parse_id(&h))) else {
        return Err(Error::Device(format!("respuesta inesperada del dongle a pair: {reply:?} (¿firmware anterior a 1.5.0?)")));
    };
    let shared = sec::x25519(&private, &pub_d);
    if !sec::contributory(&shared) {
        return Err(Error::Device(sec::MSG_IMPOSTOR.into()));
    }
    let k = sec::owner_key(&shared, &id, &cid);
    ctl.keyring.lock().unwrap().add(&id, riotkvm_core::name::DEFAULT, &k, None)?;
    finish(app, ctl, Ok(sec::hex(&id)))
}

pub fn forget(app: &mut App, what: &str, local: bool) -> Result<i32> {
    let ctl = ctl_for(app, None);
    let Some(id) = ctl.keyring.lock().unwrap().find(what) else {
        return Err(Error::Usage(format!("no hay ningún dongle emparejado que se llame o empiece por {what:?} (riotkvm dongles)")));
    };
    let mut freed = false;
    if !local && matches!(app.choice(), Choice::Ble | Choice::Auto) {
        // liberar el hueco en el dongle (FORGET 0xFF): solo si se alcanza y no lo usa otro
        ctl.connect_to(&id, false);
        match BleTransport::open(select::ble_connector()?, Box::new(riotkvm_core::ble_v1::BleV1::new()), BleOptions { ctl: ctl.clone(), ..BleOptions::default() }, Duration::from_secs_f64(app.cli.ble_timeout)) {
            Ok(mut t) => {
                freed = t.send("forget me", false).and_then(|_| t.flush()).is_ok();
                let _ = t.close();
            }
            Err(e) => put(&app.env.stderr, &format!("riotkvm: no se ha podido liberar el hueco en el dongle ({e}); se olvida aquí igualmente")),
        }
    }
    ctl.keyring.lock().unwrap().forget(&id)?;
    app.emit(json!({ "forgotten": id, "freed": freed }), Some(format!("olvidado {id}{}", if freed { " (y liberado en el dongle)" } else { "" })));
    Ok(0)
}

pub fn owners(app: &mut App, remove: Option<u8>) -> Result<i32> {
    app.with_kvm(|app, kvm| {
        if let Some(n) = remove {
            kvm.raw(&format!("forget {n}"))?;
            kvm.t.confirm()?;
        }
        let list = kvm.owners()?;
        let me = Store::open().client_id;
        let text = list.iter().map(|o| format!("{}  {}  {}{}", o.slot, o.client_id, o.name, if o.client_id == sec::hex(&me) { "  (este equipo)" } else { "" })).collect::<Vec<_>>().join("\n");
        app.emit(json!({ "owners": list }), Some(if text.is_empty() { "(sin propietarios)".into() } else { text }));
        Ok(0)
    })
}
