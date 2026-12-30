//! Selección de transporte: BLE (si hay dongle anunciando) o serie, mock, o BLE simulado.

use super::ble::{mockble::MockDongle, BleCtl, BleOptions, BleTransport, Seen};
use super::{MockTransport, SerialTransport, Transport};
use crate::ble_v1::{sim::Sim, BleV1};
use crate::error::{Error, Result};
use std::time::Duration;

/// Qué transporte quiere el usuario (`--port`/`--ble`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// BLE si hay un dongle anunciando; si no, serie.
    Auto,
    Ble,
    /// Puerto concreto (o `None` = autodetectar el dongle por VID/PID).
    Serial(Option<String>),
    Mock,
    /// Dongle BLE v1 simulado en memoria (sin hardware).
    BleMock,
}

impl Choice {
    pub fn parse(port: Option<&str>, ble: bool) -> Choice {
        match (port, ble) {
            (Some("mock"), _) => Choice::Mock,
            (Some("ble-mock"), _) => Choice::BleMock,
            (Some("ble"), _) | (None, true) => Choice::Ble,
            (Some("auto"), _) | (None, false) => Choice::Auto,
            (Some("serial"), _) => Choice::Serial(None),
            (Some(p), _) => Choice::Serial(Some(p.into())),
        }
    }
}

/// Enlace simulado conectado al dongle simulado `sim`: escrituras, INFO, anuncio, conexiones nuevas y cortes.
pub fn sim_link(sim: &Sim) -> MockDongle {
    let link = MockDongle::new();
    let s = sim.clone();
    link.set_responder(move |w| s.handle(w));
    let s = sim.clone();
    link.set_info_fn(move || s.info_bytes());
    let s = sim.clone();
    link.set_adv_fn(move || s.adv());
    let s = sim.clone();
    link.set_on_connect(move || {
        s.relink();
    });
    let s = sim.clone();
    link.set_cut_check(move || s.take_cut(s.current()));
    link
}

fn wait_connected(t: &BleTransport) {
    // se espera por CONDICIÓN (enlace conectado, hasta 20 s), no un sleep fijo: en un equipo cargado 30 ms no bastan
    let t0 = std::time::Instant::now();
    while !t.link_state().map(|s| s.is_connected()).unwrap_or(true) && t0.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// BLE simulado completo con firmware anterior a 1.5.0 (en claro): transporte + handle del dongle simulado (estado HID)
/// y del enlace (cortes).
pub fn ble_sim(opts: BleOptions) -> (BleTransport, Sim, MockDongle) {
    let sim = Sim::new();
    let link = sim_link(&sim);
    let t = BleTransport::spawn(link.connector(), Box::new(BleV1::new()), opts);
    wait_connected(&t);
    // al suscribirse el dongle real envía STATE: lo imitamos al conectar
    link.notify(&sim.state_evt());
    (t, sim, link)
}

/// Dongle simulado con firmware 1.5.0 ya emparejado con el almacén de `ctl` (en memoria si es el de por defecto).
pub fn paired_sim(ctl: &BleCtl) -> Sim {
    let sim = Sim::secure();
    let key: crate::sec::Key = crate::sec::random();
    let did = sim.dongle_id().unwrap();
    let mut st = ctl.keyring.lock().unwrap();
    sim.add_owner(st.client_id, key, &ctl.host_name);
    let _ = st.add(&did, crate::name::DEFAULT, &key, Some("mock:00"));
    sim
}

/// BLE simulado con firmware 1.5.0: emparejado con este cliente, autenticado y cifrado (`--port ble-mock`).
pub fn ble_sim_secure(opts: BleOptions) -> (BleTransport, Sim, MockDongle) {
    let sim = paired_sim(&opts.ctl);
    let link = sim_link(&sim);
    let t = BleTransport::spawn(link.connector(), Box::new(BleV1::new()), opts);
    wait_connected(&t);
    (t, sim, link)
}

/// Vecinos simulados para la lista de la pestaña Dongles con `--port ble-mock`: el conectado y otros de ejemplo.
pub fn mock_neighbors(ctl: &BleCtl) -> Vec<Seen> {
    use crate::sec::{Adv, F_HAS_OWNERS, F_IN_USE, F_PAIRING};
    let seen = |id: &str, name: &str, rssi: i16, adv: Option<Adv>| Seen { id: id.into(), name: Some(name.into()), rssi: Some(rssi), services: vec![super::ble::SERVICE_UUID.into()], ours: true, adv };
    let mut out = Vec::new();
    let st = ctl.keyring.lock().unwrap();
    for (n, (id, e)) in st.list().into_iter().enumerate() {
        let did = crate::sec::parse_id(&id).unwrap_or_default();
        let flags = F_HAS_OWNERS | if ctl.connected() == Some(did) { F_IN_USE } else { 0 };
        out.push(seen(e.ble.first().map(String::as_str).unwrap_or("mock:00"), &e.name, -48 - 9 * n as i16, Some(Adv { dongle_id: did, flags })));
    }
    out.push(seen("mock:01", "Taller", -63, Some(Adv { dongle_id: [0x7a, 0x11, 0, 0, 0, 0, 0, 1], flags: F_HAS_OWNERS | F_IN_USE })));
    out.push(seen("mock:02", "RiotKVM", -70, Some(Adv { dongle_id: [0x5e, 0x22, 0, 0, 0, 0, 0, 2], flags: F_PAIRING })));
    out.push(seen("mock:03", "Lab-2", -82, Some(Adv { dongle_id: [0x3c, 0x33, 0, 0, 0, 0, 0, 3], flags: F_HAS_OWNERS })));
    out.push(seen("mock:04", "QKVM", -88, None));
    out
}

/// Lo que se ve por BLE ahora mismo (para listar dongles), según el transporte elegido.
pub fn scan_dongles(choice: &Choice, ctl: &BleCtl, window: Duration) -> Result<Vec<Seen>> {
    match choice {
        Choice::BleMock => Ok(mock_neighbors(ctl)),
        Choice::Mock | Choice::Serial(_) => Err(Error::Usage("la lista de dongles es por Bluetooth: usa --port ble (o auto)".into())),
        Choice::Ble | Choice::Auto => super::ble::scan_devices(window, false),
    }
}

/// `RIOTKVM_BLE_TAKE=1`: conectar aunque otro propietario esté usando el dongle (la CLI con `--take`).
pub fn take_from_env() -> bool {
    crate::config::env("BLE_TAKE").is_some_and(|v| !matches!(v.trim(), "" | "0" | "false"))
}

/// Opciones BLE de los binarios: el almacén del directorio de estado y, con `RIOTKVM_BLE_TAKE`, desplazar.
pub fn ble_options() -> BleOptions {
    ble_options_take(take_from_env())
}

pub fn ble_options_take(take: bool) -> BleOptions {
    let ctl = BleCtl::from_state_dir();
    if take {
        ctl.set_prefs(crate::dongles::Prefs { take: true, ..Default::default() });
    }
    BleOptions { ctl, ..BleOptions::default() }
}

#[cfg(feature = "ble")]
pub fn ble_connector() -> Result<Box<dyn super::ble::GattConnector>> {
    Ok(Box::new(super::ble::native::NativeConnector::new()?))
}

#[cfg(not(feature = "ble"))]
pub fn ble_connector() -> Result<Box<dyn super::ble::GattConnector>> {
    Err(Error::Usage("este binario se compiló sin soporte BLE (feature `ble`)".into()))
}

/// BLE real, sin esperar enlace (GUI): el estado se sigue con `link_state`/`poll_events`.
pub fn spawn_ble() -> Result<BleTransport> {
    spawn_ble_with(ble_options())
}

pub fn spawn_ble_with(opts: BleOptions) -> Result<BleTransport> {
    Ok(BleTransport::spawn(ble_connector()?, Box::new(BleV1::new()), opts))
}

/// BLE real esperando el enlace hasta `timeout` (CLI).
pub fn open_ble(timeout: Duration) -> Result<BleTransport> {
    open_ble_with(timeout, ble_options())
}

pub fn open_ble_with(timeout: Duration, opts: BleOptions) -> Result<BleTransport> {
    BleTransport::open(ble_connector()?, Box::new(BleV1::new()), opts, timeout)
}

/// ¿Hay un dongle anunciando el servicio? (escaneo corto, con salida anticipada al verlo)
#[cfg(feature = "ble")]
pub fn ble_advertising(window: Duration) -> bool {
    super::ble::native::probe(window).unwrap_or(false)
}
#[cfg(not(feature = "ble"))]
pub fn ble_advertising(_window: Duration) -> bool {
    false
}

/// Abre según la elección. `ble_timeout`: espera de enlace para BLE bloqueante.
pub fn open(choice: &Choice, ble_timeout: Duration) -> Result<Box<dyn Transport>> {
    open_take(choice, ble_timeout, take_from_env())
}

/// Como `open`; `take` = quitar el dongle a otro propietario que lo esté usando (CLI `--take`; el MCP nunca).
pub fn open_take(choice: &Choice, ble_timeout: Duration, take: bool) -> Result<Box<dyn Transport>> {
    let open_ble = |t: Duration| open_ble_with(t, ble_options_take(take));
    match choice {
        Choice::Mock => Ok(Box::new(MockTransport::new())),
        Choice::BleMock => Ok(Box::new(ble_sim_secure(BleOptions::default()).0)),
        Choice::Serial(p) => Ok(Box::new(SerialTransport::open(p.as_deref())?)),
        // un anuncio perdido o un enlace que cae nada más conectar es normal en BLE: segundo intento
        Choice::Ble => Ok(Box::new(open_ble(ble_timeout).or_else(|e| if e.message().starts_with('[') { Err(e) } else { open_ble(ble_timeout) })?)),
        Choice::Auto => {
            if ble_advertising(Duration::from_millis(1200)) {
                match open_ble(ble_timeout).or_else(|e| if e.message().starts_with('[') { Err(e) } else { open_ble(ble_timeout) }) {
                    Ok(t) => return Ok(Box::new(t)),
                    // no es tuyo, en uso por otro...: decirlo, no caer a «no hay dongle por serie»
                    Err(e) if e.message().starts_with('[') && SerialTransport::open(None).is_err() => return Err(e),
                    Err(_) => {}
                }
            }
            SerialTransport::open(None).map(|t| Box::new(t) as Box<dyn Transport>).map_err(|e| match e {
                Error::DeviceNotFound(_) => Error::DeviceNotFound("no hay dongle: ni anunciando por BLE ni por serie (VID 1209:0001); usa --port COMx o --ble".into()),
                o => o,
            })
        }
    }
}
