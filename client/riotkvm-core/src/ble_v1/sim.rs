//! Dongle BLE v1 simulado (para pruebas y `--port ble-mock`): interpreta registros CMD, mantiene el estado
//! HID y responde con STATE/PONG/ERR como describe PROTOCOL.md.

use super::*;
use crate::sec::{self, Id, Key};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

#[derive(Debug, Default, Clone)]
pub struct SimState {
    pub keys: BTreeSet<u8>,
    pub buttons_rel: u8,
    pub buttons_abs: u8,
    pub abs: (u16, u16),
    pub rel_total: (i64, i64),
    pub wheel_total: i64,
    pub mode: u8,
    pub flags: u8,
    pub leds: u8,
    pub log: Vec<(u8, Vec<u8>)>,
    /// Ajuste de la luz (SET_LED). `None` = simula un firmware anterior a 1.2.0 (responde UNKNOWN_OP).
    pub led: Option<[u8; 5]>,
    /// Nombre (SET_NAME). `None` = simula un firmware anterior a 1.3.0 (responde UNKNOWN_OP; INFO sin nombre).
    pub name: Option<String>,
    /// Admite SYNC (firmware 1.4.0). `false` = simula uno anterior.
    pub sync: bool,
    /// Admite GET_STATS (caps bit9). `false` = simula un firmware anterior.
    pub stats: bool,
    /// Las próximas N órdenes de teclado se pierden con ERR BUSY.
    pub busy: u32,
    pub t0: Option<std::time::Instant>,
    /// Propietarios y cifrado (firmware 1.5.0, BLE proto 2). `None` = firmware anterior (en claro).
    pub sec: Option<SecSim>,
}

/// Lado del dongle de docs/PROPIEDAD.md.
#[derive(Debug, Clone, Default)]
pub struct SecSim {
    pub dongle_id: Id,
    /// `(client_id, K, nombre)`, hasta 4.
    pub owners: Vec<(Id, Key, String)>,
    /// Emparejamiento abierto con BOOT (sin propietarios lo está siempre).
    pub boot_pairing: bool,
    pub conns: BTreeMap<u32, SimConn>,
    next_conn: u32,
    /// Conexión de las escrituras de `handle`.
    pub cur: u32,
    /// La única conexión autenticada.
    pub authed: Option<u32>,
    /// Conexiones que el dongle ha cortado (y por qué): bloque que no descifra, desplazada, liberado...
    pub cut: Vec<(u32, String)>,
    /// Órdenes descartadas por llegar sin autenticar.
    pub refused: u32,
    /// Conexión del enlace simulado (MockDongle): se cierra al abrir la siguiente.
    link_conn: Option<u32>,
}

impl SecSim {
    pub fn pairing(&self) -> bool {
        self.boot_pairing || self.owners.is_empty()
    }
    /// `flags` del anuncio / `sec_flags` de INFO.
    pub fn flags(&self) -> u8 {
        (self.pairing() as u8 * sec::F_PAIRING) | (self.authed.is_some() as u8 * sec::F_IN_USE) | (!self.owners.is_empty() as u8 * sec::F_HAS_OWNERS)
    }
}

/// Una conexión BLE con el dongle simulado.
#[derive(Debug, Default)]
pub struct SimConn {
    hello: sec::Chunks,
    pair: sec::Chunks,
    client_id: Option<Id>,
    nonce_c: [u8; 16],
    nonce_d: Option<[u8; 16]>,
    pub authed: bool,
    tx: Option<sec::Cipher>,
    rx: Option<sec::Cipher>,
}

/// Copia para inspeccionar el estado (`Sim::state`): sin las claves de sesión, que no se duplican (mismo nonce).
impl Clone for SimConn {
    fn clone(&self) -> SimConn {
        SimConn { hello: self.hello.clone(), pair: self.pair.clone(), client_id: self.client_id, nonce_c: self.nonce_c, nonce_d: self.nonce_d, authed: self.authed, tx: None, rx: None }
    }
}

#[derive(Clone)]
pub struct Sim(pub Arc<Mutex<SimState>>);

impl Sim {
    /// Estado inicial: host enumerado, HID y SD disponibles, modo C.
    pub fn new() -> Sim {
        Sim(Arc::new(Mutex::new(SimState { mode: 2, flags: 0b0011_0101, t0: Some(std::time::Instant::now()), led: Some([0, 0, 255, 70, 35]), name: Some(crate::name::DEFAULT.into()), sync: true, stats: true, ..Default::default() })))
    }
    /// Firmware 1.5.0 (BLE proto 2): propietarios y cifrado, sin propietarios (emparejamiento automático).
    pub fn secure() -> Sim {
        let sim = Sim::new();
        sim.0.lock().unwrap().sec = Some(SecSim { dongle_id: sec::dongle_id_from_mac(&sec::random()), ..Default::default() });
        sim
    }
    pub fn state(&self) -> SimState {
        self.0.lock().unwrap().clone()
    }
    /// Empareja a mano un propietario (como si ya hubiera hecho PAIR).
    pub fn add_owner(&self, client_id: Id, key: Key, name: &str) {
        let mut s = self.0.lock().unwrap();
        let sc = s.sec.as_mut().expect("simulador sin propietarios (Sim::secure)");
        sc.owners.retain(|o| o.0 != client_id);
        sc.owners.push((client_id, key, name.into()));
    }
    /// Como mantener BOOT 2,5 s.
    pub fn open_pairing(&self) {
        self.0.lock().unwrap().sec.as_mut().expect("Sim::secure").boot_pairing = true;
    }
    pub fn dongle_id(&self) -> Option<Id> {
        self.0.lock().unwrap().sec.as_ref().map(|s| s.dongle_id)
    }
    /// Lo que anunciaría (manufacturer data). `None` = firmware antiguo.
    pub fn adv(&self) -> Option<sec::Adv> {
        self.0.lock().unwrap().sec.as_ref().map(|s| sec::Adv { dongle_id: s.dongle_id, flags: s.flags() })
    }
    /// Nueva conexión BLE (sigue habiendo las demás: hasta 3 en el firmware). Sus escrituras van por `handle_on`.
    pub fn connect(&self) -> u32 {
        let mut s = self.0.lock().unwrap();
        let Some(sc) = s.sec.as_mut() else { return 0 };
        sc.next_conn += 1;
        let id = sc.next_conn;
        sc.conns.insert(id, SimConn::default());
        sc.cur = id;
        id
    }
    /// Un único enlace (MockDongle): se cierran las conexiones anteriores y se abre otra.
    pub fn relink(&self) -> u32 {
        let old = self.0.lock().unwrap().sec.as_ref().and_then(|s| s.link_conn);
        if let Some(c) = old {
            self.disconnect(c);
        }
        let c = self.connect();
        if let Some(sc) = self.0.lock().unwrap().sec.as_mut() {
            sc.link_conn = Some(c);
        }
        c
    }
    /// Se cierra una conexión (el dongle suelta todo si era la autenticada).
    pub fn disconnect(&self, conn: u32) {
        let mut s = self.0.lock().unwrap();
        let Some(sc) = s.sec.as_mut() else { return };
        sc.conns.remove(&conn);
        if sc.authed == Some(conn) {
            sc.authed = None;
            s.keys.clear();
            s.buttons_rel = 0;
            s.buttons_abs = 0;
        }
    }
    /// Motivo por el que el dongle ha cortado la conexión `conn`, si lo ha hecho (y lo olvida).
    pub fn take_cut(&self, conn: u32) -> Option<String> {
        let mut s = self.0.lock().unwrap();
        let sc = s.sec.as_mut()?;
        let i = sc.cut.iter().position(|c| c.0 == conn)?;
        Some(sc.cut.remove(i).1)
    }
    /// Hace de cliente (otro equipo) en la conexión `conn` hasta autenticarse, emparejando antes si `pair`.
    pub fn authenticate(&self, conn: u32, cid: Id, key: Option<Key>, pair: Option<&str>) -> crate::Result<sec::Authed> {
        let did = self.dongle_id().expect("Sim::secure");
        let (mut h, mut out) = sec::Handshake::start(did, cid, key, pair)?;
        for _ in 0..10 {
            let mut next = Vec::new();
            for w in out.drain(..) {
                let mut evts = self.handle_on(conn, &w).into_iter();
                while let Some(evt) = evts.next() {
                    match h.on_evt(&evt)? {
                        sec::Step::Send(r) => next.extend(r),
                        sec::Step::Wait => {}
                        sec::Step::Done(mut a) => {
                            // tras AUTHED el dongle manda STATE ya cifrado
                            for e in evts {
                                let st = BleV1::new().decode(&a.rx.open(&e).expect("STATE cifrado"));
                                assert!(matches!(st.as_slice(), [Decoded::Reply(_), Decoded::Status(_)]), "{st:?}");
                            }
                            return Ok(*a);
                        }
                    }
                }
            }
            out = next;
        }
        Err(crate::Error::Transport("el apretón de manos no terminó".into()))
    }
    /// Conexión de `handle`.
    pub fn current(&self) -> u32 {
        self.0.lock().unwrap().sec.as_ref().map(|s| s.cur).unwrap_or(0)
    }
    pub fn set_flags(&self, flags: u8) {
        self.0.lock().unwrap().flags = flags;
    }
    /// INFO como el firmware 1.3.0 (14+n bytes con luz y nombre), 1.2.0 (13, `name: None`) o de 8 bytes si simula uno
    /// anterior (`led: None`).
    pub fn info_bytes(&self) -> Vec<u8> {
        let s = self.0.lock().unwrap();
        let mut b = vec![PROTO_VERSION, 1, 2, s.mode, 0x3f, 0, 0, 0];
        if let Some(l) = s.led {
            b[4] |= 0x40;
            b.extend_from_slice(&l);
            if let Some(n) = &s.name {
                b[2] = 3; // 1.3.0
                b[4] |= 0x80;
                b.extend_from_slice(&crate::name::payload(n));
                if s.sync {
                    b[2] = 4; // 1.4.0
                    b[5] |= 1;
                }
                if s.sync && s.stats {
                    b[5] |= 2; // GET_STATS
                }
                if let Some(sc) = &s.sec {
                    b[0] = PROTO_SEC;
                    b[2] = 5; // 1.5.0
                    b[5] |= (sec::CAP_SEC >> 8) as u8;
                    b.extend_from_slice(&sc.dongle_id);
                    b.push(sc.flags());
                }
            }
        }
        b
    }
    /// STATE (en claro: solo para el firmware antiguo; el de 1.5.0 lo manda cifrado tras AUTHED).
    pub fn state_evt(&self) -> Vec<u8> {
        let s = self.0.lock().unwrap();
        record(STATE, &[s.flags, s.leds, s.mode])
    }
    /// Procesa una escritura CMD de la conexión actual y devuelve las notificaciones EVT a enviar.
    pub fn handle(&self, write: &[u8]) -> Vec<Vec<u8>> {
        let conn = self.current();
        self.handle_on(conn, write)
    }

    /// Procesa una escritura CMD de la conexión `conn`.
    pub fn handle_on(&self, conn: u32, write: &[u8]) -> Vec<Vec<u8>> {
        let mut s = self.0.lock().unwrap();
        if s.sec.is_none() {
            let e = exec(&mut s, write);
            return if e.is_empty() { vec![] } else { vec![e] };
        }
        let Some(c) = s.sec.as_ref().unwrap().conns.get(&conn) else { return vec![] }; // conexión cortada
        if !c.authed {
            return handshake(&mut s, conn, write);
        }
        let sc = s.sec.as_mut().unwrap();
        let c = sc.conns.get_mut(&conn).unwrap();
        let Some(plain) = c.rx.as_mut().unwrap().open(write) else {
            // un bloque que no descifra corta la conexión
            sc.conns.remove(&conn);
            sc.authed = None;
            sc.cut.push((conn, "bloque cifrado inválido".into()));
            return vec![];
        };
        let (recs, truncated) = split_records(&plain);
        let mut evts = Vec::new();
        let mut cut = None;
        for (op, p) in recs {
            match op {
                sec::OWNERS if p.is_empty() => {
                    let sc = s.sec.as_ref().unwrap();
                    for (i, (cid, _, name)) in sc.owners.iter().enumerate() {
                        let mut b = vec![i as u8];
                        b.extend_from_slice(cid);
                        b.push(name.len() as u8);
                        b.extend_from_slice(name.as_bytes());
                        evts.extend(sec::chunked(sec::OWNER, &b).concat());
                    }
                }
                sec::FORGET if p.len() == 1 => {
                    let sc = s.sec.as_mut().unwrap();
                    let me = sc.conns.get(&conn).and_then(|c| c.client_id);
                    let slot = if p[0] == 0xFF { sc.owners.iter().position(|o| Some(o.0) == me) } else { Some(p[0] as usize) };
                    match slot.filter(|&i| i < sc.owners.len()) {
                        Some(i) => {
                            let gone = sc.owners.remove(i).0;
                            if Some(gone) == me {
                                cut = Some("liberado: ya no es propietario".to_string());
                            }
                        }
                        None => evts.extend(record(ERR, &[op, 2])),
                    }
                }
                sec::OWNERS | sec::FORGET => evts.extend(record(ERR, &[op, 4])),
                _ => evts.extend(exec(&mut s, &record(op, p))),
            }
        }
        if truncated {
            evts.extend(record(ERR, &[0, 4]));
        }
        let sc = s.sec.as_mut().unwrap();
        let out = if evts.is_empty() { vec![] } else { vec![sc.conns.get_mut(&conn).unwrap().tx.as_mut().unwrap().seal(&evts)] };
        if let Some(why) = cut {
            sc.conns.remove(&conn);
            sc.authed = None;
            sc.cut.push((conn, why));
        }
        out
    }
}

/// Antes de autenticar: HELLO / AUTH / PAIR; cualquier otra orden se descarta con ERR AUTH y NEED_AUTH.
fn handshake(s: &mut SimState, conn: u32, write: &[u8]) -> Vec<Vec<u8>> {
    let (recs, _) = split_records(write);
    let mut plain: Vec<u8> = Vec::new();
    let mut after: Vec<Vec<u8>> = Vec::new();
    for (op, p) in recs {
        let sc = s.sec.as_mut().unwrap();
        let did = sc.dongle_id;
        let pairing = sc.pairing();
        let n_owners = sc.owners.len();
        let c = sc.conns.get_mut(&conn).unwrap();
        match op {
            sec::HELLO => {
                if !c.hello.push(p) {
                    plain.extend(record(ERR, &[op, 4]));
                    continue;
                }
                if c.hello.data().len() < 24 {
                    continue;
                }
                let d = c.hello.data().to_vec();
                c.hello.clear();
                let cid: Id = d[..8].try_into().unwrap();
                if !sc.owners.iter().any(|o| o.0 == cid) {
                    plain.extend(record(ERR, &[op, sec::ERR_NOT_OWNER]));
                    continue;
                }
                let c = sc.conns.get_mut(&conn).unwrap();
                c.client_id = Some(cid);
                c.nonce_c = d[8..24].try_into().unwrap();
                let nd: [u8; 16] = sec::random();
                c.nonce_d = Some(nd);
                plain.extend(sec::chunked(sec::CHALLENGE, &nd).concat());
            }
            sec::AUTH if p.len() == 16 => {
                let (Some(cid), Some(nd)) = (c.client_id, c.nonce_d) else {
                    plain.extend(record(ERR, &[op, sec::ERR_AUTH]));
                    plain.extend(record(sec::NEED_AUTH, &[]));
                    continue;
                };
                let nc = c.nonce_c;
                let k = sc.owners.iter().find(|o| o.0 == cid).map(|o| o.1).unwrap();
                // el reto es de un solo uso: tras un AUTH (bueno o malo) hace falta otro HELLO
                sc.conns.get_mut(&conn).unwrap().nonce_d = None;
                if !sec::ct_eq(&sec::mac_c(&k, &did, &cid, &nc, &nd), p) {
                    plain.extend(record(ERR, &[op, sec::ERR_AUTH]));
                    plain.extend(record(sec::NEED_AUTH, &[]));
                    continue;
                }
                // solo una autenticada: la nueva desplaza a la anterior
                let displaced = sc.authed.filter(|&o| o != conn);
                if let Some(old) = displaced {
                    sc.conns.remove(&old);
                    sc.cut.push((old, "desplazado por otro propietario".into()));
                }
                sc.authed = Some(conn);
                let (k_cd, k_dc) = sec::session_keys(&k, &nc, &nd);
                let c = sc.conns.get_mut(&conn).unwrap();
                c.authed = true;
                c.rx = Some(sec::Cipher::new(&k_cd, sec::Dir::Cd));
                let mut tx = sec::Cipher::new(&k_dc, sec::Dir::Dc);
                let mut a = sec::mac_d(&k, &did, &cid, &nc, &nd).to_vec();
                a.push(displaced.is_some() as u8);
                plain.extend(record(sec::AUTHED, &a));
                // como al suscribirse: el estado, ya cifrado
                after.push(tx.seal(&record(STATE, &[s.flags, s.leds, s.mode])));
                s.sec.as_mut().unwrap().conns.get_mut(&conn).unwrap().tx = Some(tx);
                break; // lo que venga detrás ya va cifrado
            }
            sec::PAIR => {
                if !c.pair.push(p) {
                    plain.extend(record(ERR, &[op, 4]));
                    continue;
                }
                let d = c.pair.data().to_vec();
                if d.len() < 41 || d.len() < 41 + d[40] as usize {
                    continue;
                }
                c.pair.clear();
                let cid: Id = d[..8].try_into().unwrap();
                let already = sc.owners.iter().any(|o| o.0 == cid);
                if !pairing {
                    plain.extend(record(ERR, &[op, sec::ERR_NOT_PAIRING]));
                } else if n_owners >= sec::MAX_OWNERS && !already {
                    plain.extend(record(ERR, &[op, sec::ERR_FULL]));
                } else {
                    let pub_c: [u8; 32] = d[8..40].try_into().unwrap();
                    let name = String::from_utf8_lossy(&d[41..41 + d[40] as usize]).into_owned();
                    let private: [u8; 32] = sec::random();
                    let k = sec::owner_key(&sec::x25519(&private, &pub_c), &did, &cid);
                    sc.owners.retain(|o| o.0 != cid);
                    sc.owners.push((cid, k, name));
                    sc.boot_pairing = false;
                    plain.extend(sec::chunked(sec::PAIR_OK, &sec::public_key(&private)).concat());
                }
            }
            _ => {
                sc.refused += 1;
                plain.extend(record(ERR, &[op, sec::ERR_AUTH]));
                plain.extend(record(sec::NEED_AUTH, &[]));
            }
        }
    }
    let mut out = if plain.is_empty() { vec![] } else { vec![plain] };
    out.extend(after);
    out
}

/// Ejecuta registros v1 (en claro) y devuelve los EVT concatenados.
fn exec(s: &mut SimState, write: &[u8]) -> Vec<u8> {
    {
        let (recs, truncated) = split_records(write);
        let mut evts: Vec<u8> = Vec::new();
        let hid_ok = s.flags & 0x10 != 0;
        let host = s.flags & 1 != 0;
        for (op, p) in recs {
            s.log.push((op, p.to_vec()));
            let err = |code: u8, evts: &mut Vec<u8>| evts.extend(record(ERR, &[op, code]));
            match (op, p.len()) {
                (KEY_DOWN | KEY_UP | RELEASE_ALL | MOUSE_REL | MOUSE_ABS | BUTTONS_REL | BUTTONS_ABS | WHEEL, _) if !hid_ok => err(6, &mut evts),
                (KEY_DOWN | KEY_UP | RELEASE_ALL | MOUSE_REL | MOUSE_ABS | BUTTONS_REL | BUTTONS_ABS | WHEEL, _) if !host => err(5, &mut evts),
                (KEY_DOWN | KEY_UP, 1) if s.busy > 0 => {
                    s.busy -= 1;
                    err(1, &mut evts)
                }
                (KEY_DOWN, 1) => {
                    let u = p[0];
                    if !((1..=0xA4).contains(&u) || (0xE0..=0xE7).contains(&u)) {
                        err(2, &mut evts)
                    } else if !(0xE0..=0xE7).contains(&u) && s.keys.iter().filter(|k| !(0xE0..=0xE7).contains(*k)).count() >= 6 && !s.keys.contains(&u) {
                        err(8, &mut evts)
                    } else {
                        s.keys.insert(u);
                    }
                }
                (KEY_UP, 1) => {
                    s.keys.remove(&p[0]);
                }
                (RELEASE_ALL, 0) => {
                    s.keys.clear();
                    s.buttons_rel = 0;
                    s.buttons_abs = 0;
                }
                (MOUSE_REL, 2 | 4) => {
                    let c = |v: u8| (v as i8).max(-127) as i64;
                    s.rel_total.0 += c(p[0]);
                    s.rel_total.1 += c(p[1]);
                    if p.len() == 4 {
                        s.wheel_total += c(p[2]);
                    }
                }
                (MOUSE_ABS, 4 | 6) => {
                    s.abs = (u16::from_le_bytes([p[0], p[1]]).min(32767), u16::from_le_bytes([p[2], p[3]]).min(32767));
                    if p.len() == 6 {
                        s.wheel_total += (p[4] as i8) as i64;
                    }
                }
                (BUTTONS_REL, 1) => {
                    if p[0] > 0x1F {
                        err(2, &mut evts)
                    } else {
                        s.buttons_rel = p[0]
                    }
                }
                (BUTTONS_ABS, 1) => {
                    if p[0] > 0x1F {
                        err(2, &mut evts)
                    } else {
                        s.buttons_abs = p[0]
                    }
                }
                (WHEEL, 2) => s.wheel_total += (p[0] as i8) as i64,
                (PING, 2) => {
                    let t = s.t0.map(|t| t.elapsed().as_micros() as u32).unwrap_or(0);
                    let mut pl = p.to_vec();
                    pl.extend_from_slice(&t.to_le_bytes());
                    evts.extend(record(PONG, &pl));
                }
                (SYNC, 2) if s.sync => evts.extend(record(SYNCED, &[p[0], p[1], if !host { 5 } else { 0 }])),
                (GET_STATE, 0) => evts.extend(record(STATE, &[s.flags, s.leds, s.mode])),
                (GET_STATS, 0 | 1) if s.stats => {
                    if p.first() == Some(&1) {
                        s.log.clear();
                    }
                    let n = |o: u8| s.log.iter().filter(|(op, _)| *op == o).count() as u32;
                    let pages = [[n(KEY_DOWN) + n(KEY_UP), 0, n(MOUSE_REL), 0], [n(MOUSE_ABS), 0, 0, 0], [s.log.len() as u32, 0, 0, 1]];
                    for (i, pg) in pages.iter().enumerate() {
                        let mut b = vec![i as u8];
                        pg.iter().for_each(|v| b.extend_from_slice(&v.to_le_bytes()));
                        evts.extend(record(STATS, &b));
                    }
                }
                (SET_MODE, 1) if p[0] <= 2 => {
                    s.mode = p[0];
                    evts.extend(record(STATE, &[s.flags, s.leds, s.mode]));
                }
                (SET_MODE, 1) => err(2, &mut evts),
                (SET_LED, _) if s.led.is_none() => err(3, &mut evts),
                (SET_LED, 5) if p[0] <= 2 && p[4] <= 100 => s.led = Some([p[0], p[1], p[2], p[3], p[4]]),
                (SET_LED, 5) => err(2, &mut evts),
                (SET_NAME, _) if s.name.is_none() => err(3, &mut evts),
                (SET_NAME, n) if n >= 1 && p[0] as usize == n - 1 => {
                    // como el firmware: sin recortar espacios (" a" -> RANGE)
                    let v = match std::str::from_utf8(&p[1..]) {
                        _ if p[0] == 0 => Ok(crate::name::DEFAULT.to_string()),
                        Ok(t) if crate::name::validate(t).ok().as_deref() == Some(t) => Ok(t.to_string()),
                        _ => Err(()),
                    };
                    match v {
                        Ok(v) => s.name = Some(v),
                        Err(_) => err(2, &mut evts),
                    }
                }
                (0x01..=0x14, _) => err(4, &mut evts),
                _ => err(3, &mut evts),
            }
        }
        if truncated {
            evts.extend(record(ERR, &[0, 4]));
        }
        evts
    }
}

impl Default for Sim {
    fn default() -> Self {
        Sim::new()
    }
}
