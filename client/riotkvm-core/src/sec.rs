//! Propiedad y cifrado del dongle (docs/PROPIEDAD.md, BLE proto 2): primitivas criptográficas, trozos de registros
//! largos y el apretón de manos del lado del cliente (PAIR -> PAIR_OK, HELLO -> CHALLENGE -> AUTH -> AUTHED).
//!
//! - Clave de propietario `K` = HKDF-SHA256(X25519(priv, pub_otro), salt = dongle_id ‖ client_id, "riotkvm owner v1").
//! - Autenticación mutua con HMAC-SHA256 recortado a 16 B.
//! - Sesión: un bloque AES-128-CCM (tag de 8 B) por escritura CMD y por notificación EVT, nonce con contador implícito.
//!
//! El simulador del dongle (`ble_v1::sim`) usa estas mismas funciones para el otro lado.

use crate::error::{Error, Result};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

pub type Key = [u8; 32];
pub type Id = [u8; 8];

// ---- ops (BLE proto 2) ----
pub const HELLO: u8 = 0x20;
pub const AUTH: u8 = 0x21;
pub const PAIR: u8 = 0x22;
pub const OWNERS: u8 = 0x24;
pub const FORGET: u8 = 0x25;
pub const CHALLENGE: u8 = 0x86;
pub const AUTHED: u8 = 0x87;
pub const PAIR_OK: u8 = 0x88;
pub const NEED_AUTH: u8 = 0x89;
pub const OWNER: u8 = 0x8A;

// ---- códigos ERR nuevos ----
pub const ERR_NOT_OWNER: u8 = 9;
pub const ERR_NOT_PAIRING: u8 = 10;
pub const ERR_FULL: u8 = 11;
pub const ERR_AUTH: u8 = 12;

/// Bit de `caps` (INFO) que anuncia propietarios y cifrado.
pub const CAP_SEC: u16 = 0x400;
/// Propietarios como mucho por dongle.
pub const MAX_OWNERS: usize = 4;
/// Longitud máxima del nombre del equipo (bytes UTF-8).
pub const MAX_HOST_NAME: usize = 24;
/// Tag de AES-CCM.
pub const TAG_LEN: usize = 8;
/// Datos por trozo de los registros largos (`[parte][..16 B]`).
pub const CHUNK: usize = 16;

/// Bits de `flags` del anuncio y de `sec_flags` de INFO.
pub const F_PAIRING: u8 = 1;
pub const F_IN_USE: u8 = 2;
pub const F_HAS_OWNERS: u8 = 4;

const AUTH_C: &[u8] = b"rk-auth-c";
const AUTH_D: &[u8] = b"rk-auth-d";
const OWNER_INFO: &[u8] = b"riotkvm owner v1";
const SESSION_INFO: &[u8] = b"riotkvm session v1";

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

pub fn parse_id(s: &str) -> Option<Id> {
    unhex(s)?.try_into().ok()
}

/// Bytes aleatorios del sistema.
pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("generador aleatorio del sistema");
    b
}

/// `dongle_id` = SHA-256("riotkvm-dongle" ‖ MAC base)[..8] (lo calcula el firmware; aquí para el simulador y los vectores).
pub fn dongle_id_from_mac(mac: &[u8; 6]) -> Id {
    let mut h = Sha256::new();
    h.update(b"riotkvm-dongle");
    h.update(mac);
    h.finalize()[..8].try_into().unwrap()
}

/// Clave pública X25519 de una privada.
pub fn public_key(private: &[u8; 32]) -> [u8; 32] {
    let s = x25519_dalek::StaticSecret::from(*private);
    x25519_dalek::PublicKey::from(&s).to_bytes()
}

/// ¿Secreto X25519 válido? Uno nulo sale de una clave pública de orden bajo: no lo conoce solo el otro extremo (el
/// firmware rechaza lo mismo al emparejar).
pub fn contributory(shared: &[u8; 32]) -> bool {
    !ct_eq(shared, &[0u8; 32])
}

/// Secreto compartido X25519.
pub fn x25519(private: &[u8; 32], other_pub: &[u8; 32]) -> [u8; 32] {
    let s = x25519_dalek::StaticSecret::from(*private);
    s.diffie_hellman(&x25519_dalek::PublicKey::from(*other_pub)).to_bytes()
}

fn hkdf32(ikm: &[u8], salt: &[u8], info: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    hkdf::Hkdf::<Sha256>::new(Some(salt), ikm).expand(info, &mut out).expect("32 B caben en HKDF-SHA256");
    out
}

/// Clave de propietario a partir del secreto X25519.
pub fn owner_key(shared: &[u8; 32], dongle_id: &Id, client_id: &Id) -> Key {
    hkdf32(shared, &[dongle_id.as_slice(), client_id].concat(), OWNER_INFO)
}

fn auth_mac(k: &Key, label: &[u8], dongle_id: &Id, client_id: &Id, nonce_c: &[u8; 16], nonce_d: &[u8; 16]) -> [u8; 16] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(k).expect("HMAC admite cualquier longitud");
    for part in [label, dongle_id, client_id, nonce_c, nonce_d] {
        m.update(part);
    }
    m.finalize().into_bytes()[..16].try_into().unwrap()
}

/// `mac_c` (AUTH, cliente -> dongle).
pub fn mac_c(k: &Key, dongle_id: &Id, client_id: &Id, nonce_c: &[u8; 16], nonce_d: &[u8; 16]) -> [u8; 16] {
    auth_mac(k, AUTH_C, dongle_id, client_id, nonce_c, nonce_d)
}

/// `mac_d` (AUTHED, dongle -> cliente).
pub fn mac_d(k: &Key, dongle_id: &Id, client_id: &Id, nonce_c: &[u8; 16], nonce_d: &[u8; 16]) -> [u8; 16] {
    auth_mac(k, AUTH_D, dongle_id, client_id, nonce_c, nonce_d)
}

/// Claves de sesión `(k_cd, k_dc)`.
pub fn session_keys(k: &Key, nonce_c: &[u8; 16], nonce_d: &[u8; 16]) -> ([u8; 16], [u8; 16]) {
    let keys = hkdf32(k, &[nonce_c.as_slice(), nonce_d].concat(), SESSION_INFO);
    (keys[..16].try_into().unwrap(), keys[16..].try_into().unwrap())
}

/// Comparación en tiempo constante.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

type Ccm = ccm::Ccm<aes::Aes128, ccm::consts::U8, ccm::consts::U13>;

/// Sentido del enlace (primer byte del nonce).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// Cliente -> dongle (CMD).
    Cd = 0,
    /// Dongle -> cliente (EVT).
    Dc = 1,
}

/// Nonce de 13 B: `dir ‖ contador u64 LE ‖ 0 ×4`.
pub fn nonce(dir: Dir, ctr: u64) -> [u8; 13] {
    let mut n = [0u8; 13];
    n[0] = dir as u8;
    n[1..9].copy_from_slice(&ctr.to_le_bytes());
    n
}

/// Un sentido de la sesión cifrada: clave y contador implícito (empieza en 0 y sube 1 por bloque). Sin `Clone` a
/// propósito: dos copias cifrarían con el mismo nonce.
pub struct Cipher {
    aead: Ccm,
    dir: Dir,
    ctr: u64,
}

impl std::fmt::Debug for Cipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cipher {{ dir: {:?}, ctr: {} }}", self.dir, self.ctr)
    }
}

impl Cipher {
    pub fn new(key: &[u8; 16], dir: Dir) -> Cipher {
        use ccm::KeyInit;
        Cipher { aead: Ccm::new(key.into()), dir, ctr: 0 }
    }

    /// Cifra un bloque: `ciphertext ‖ tag:8`.
    pub fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        use ccm::aead::Aead;
        let n = nonce(self.dir, self.ctr);
        self.ctr += 1;
        self.aead.encrypt((&n).into(), plain).expect("CCM cifra cualquier bloque corto")
    }

    /// Descifra y verifica un bloque. `None` = no es auténtico (el contador no avanza: el enlace se corta igualmente).
    pub fn open(&mut self, block: &[u8]) -> Option<Vec<u8>> {
        use ccm::aead::Aead;
        if block.len() < TAG_LEN {
            return None;
        }
        let n = nonce(self.dir, self.ctr);
        let p = self.aead.decrypt((&n).into(), block).ok()?;
        self.ctr += 1;
        Some(p)
    }
}

// ---- trozos `[parte:u8][..16 B]` ----

/// Registros `[op][1+n][parte][datos]` con los datos en trozos de 16 B.
pub fn chunked(op: u8, data: &[u8]) -> Vec<Vec<u8>> {
    data.chunks(CHUNK).enumerate().map(|(i, c)| crate::ble_v1::record(op, &[&[i as u8], c].concat())).collect()
}

/// Reensambla trozos que llegan en orden (la parte 0 empieza de nuevo).
#[derive(Debug, Default, Clone)]
pub struct Chunks {
    buf: Vec<u8>,
    next: u8,
}

impl Chunks {
    /// Añade un trozo (payload con su byte de parte). `false` = fuera de orden (se descarta lo acumulado).
    pub fn push(&mut self, payload: &[u8]) -> bool {
        let Some((&part, data)) = payload.split_first() else { return false };
        if part == 0 {
            self.buf.clear();
            self.next = 0;
        }
        if part != self.next || data.len() > CHUNK {
            self.buf.clear();
            self.next = 0;
            return false;
        }
        self.buf.extend_from_slice(data);
        self.next = self.next.wrapping_add(1);
        true
    }
    pub fn data(&self) -> &[u8] {
        &self.buf
    }
    pub fn clear(&mut self) {
        self.buf.clear();
        self.next = 0;
    }
}

/// Nombre del equipo para PAIR: el pedido o el del sistema, recortado a 24 bytes sin partir caracteres.
pub fn host_name(explicit: Option<&str>) -> String {
    let raw = explicit.map(String::from).or_else(system_host_name).unwrap_or_else(|| "equipo".into());
    let raw = raw.trim().trim_end_matches(".local").to_string();
    let mut out = String::new();
    for c in raw.chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > MAX_HOST_NAME {
            break;
        }
        out.push(c);
    }
    if out.is_empty() {
        "equipo".into()
    } else {
        out
    }
}

fn system_host_name() -> Option<String> {
    if let Some(n) = std::env::var("COMPUTERNAME").ok().filter(|n| !n.trim().is_empty()) {
        return Some(n);
    }
    #[cfg(target_os = "macos")]
    if let Some(n) = run("scutil", &["--get", "ComputerName"]) {
        return Some(n);
    }
    run("hostname", &[])
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let o = std::process::Command::new(cmd).args(args).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (o.status.success() && !s.is_empty()).then_some(s)
}

// ---- mensajes de error (con el prefijo que muestran la CLI y el MCP) ----

pub const MSG_NOT_OWNER: &str = "[no-propietario] este dongle no es tuyo: empareja manteniendo BOOT 2,5 s (riotkvm pair o la pestaña Dongles)";
pub const MSG_IN_USE: &str = "[ocupado] el dongle está en uso por otro equipo; para quitárselo: riotkvm --take (o Conectar en la pestaña Dongles)";
pub const MSG_NOT_PAIRING: &str = "[no-emparejando] el dongle no está en modo emparejamiento: mantén BOOT 2,5 s (la pantalla lo indica) y repite";
pub const MSG_FULL: &str = "[lleno] el dongle ya tiene 4 propietarios: quita uno desde un equipo propietario o borra todos (BOOT 10 s)";
pub const MSG_AUTH: &str = "[autenticación] el dongle no acepta la clave guardada: empareja de nuevo (BOOT 2,5 s)";
pub const MSG_IMPOSTOR: &str = "[autenticación] el dongle no ha demostrado tener la clave: no es el tuyo o alguien lo suplanta";
pub const MSG_BAD_BLOCK: &str = "[cifrado] llegó un bloque que no descifra: se corta la conexión y se vuelve a autenticar";
pub const MSG_TIMEOUT: &str = "[autenticación] el dongle no ha contestado al apretón de manos en 5 s";
pub const MSG_INSECURE: &str = "conexión sin cifrar: el firmware del dongle es antiguo; actualízalo";

fn err_msg(code: u8) -> &'static str {
    match code {
        ERR_NOT_OWNER => MSG_NOT_OWNER,
        ERR_NOT_PAIRING => MSG_NOT_PAIRING,
        ERR_FULL => MSG_FULL,
        _ => MSG_AUTH,
    }
}

// ---- apretón de manos del cliente ----

/// Resultado del apretón de manos.
pub struct Authed {
    pub tx: Cipher,
    pub rx: Cipher,
    /// El dongle ha desplazado a otro propietario que estaba conectado.
    pub displaced: bool,
    /// Clave recién emparejada (hay que guardarla).
    pub paired: Option<Key>,
}

/// Paso del apretón de manos.
pub enum Step {
    /// Registros a escribir (en claro).
    Send(Vec<Vec<u8>>),
    /// Nada que hacer con esta notificación.
    Wait,
    Done(Box<Authed>),
}

enum Phase {
    Pair { private: [u8; 32], rx: Chunks },
    Challenge { rx: Chunks },
    Authed { nonce_d: [u8; 16] },
}

/// Lado del cliente: empareja (si se pide) y se autentica.
pub struct Handshake {
    dongle_id: Id,
    client_id: Id,
    key: Option<Key>,
    nonce_c: [u8; 16],
    phase: Phase,
    paired: Option<Key>,
}

impl Handshake {
    /// Empareja (`pair = Some(nombre del equipo)`) o se autentica con `key`. Devuelve también los primeros registros.
    pub fn start(dongle_id: Id, client_id: Id, key: Option<Key>, pair: Option<&str>) -> Result<(Handshake, Vec<Vec<u8>>)> {
        Handshake::start_with(dongle_id, client_id, key, pair, random(), random())
    }

    /// Como `start`, con la privada efímera y el nonce fijos (pruebas y vectores).
    pub fn start_with(dongle_id: Id, client_id: Id, key: Option<Key>, pair: Option<&str>, private: [u8; 32], nonce_c: [u8; 16]) -> Result<(Handshake, Vec<Vec<u8>>)> {
        let mut h = Handshake { dongle_id, client_id, key, nonce_c, phase: Phase::Challenge { rx: Chunks::default() }, paired: None };
        let first = match pair {
            Some(name) => {
                let name = host_name(Some(name));
                let mut p = client_id.to_vec();
                p.extend_from_slice(&public_key(&private));
                p.push(name.len() as u8);
                p.extend_from_slice(name.as_bytes());
                h.phase = Phase::Pair { private, rx: Chunks::default() };
                chunked(PAIR, &p)
            }
            None => {
                if h.key.is_none() {
                    return Err(Error::DeviceNotFound(MSG_NOT_OWNER.into()));
                }
                h.hello()
            }
        };
        Ok((h, first))
    }

    fn hello(&self) -> Vec<Vec<u8>> {
        chunked(HELLO, &[self.client_id.as_slice(), &self.nonce_c].concat())
    }

    /// Procesa una notificación EVT (en claro) del dongle.
    pub fn on_evt(&mut self, evt: &[u8]) -> Result<Step> {
        let (recs, _) = crate::ble_v1::split_records(evt);
        for (op, p) in recs {
            if op == crate::ble_v1::ERR && p.len() == 2 && (ERR_NOT_OWNER..=ERR_AUTH).contains(&p[1]) {
                let e = err_msg(p[1]);
                return Err(if p[1] == ERR_NOT_OWNER { Error::DeviceNotFound(e.into()) } else { Error::Device(e.into()) });
            }
            match (&mut self.phase, op) {
                (Phase::Pair { private, rx }, PAIR_OK) => {
                    if !rx.push(p) {
                        return Err(Error::Transport("[emparejar] PAIR_OK fuera de orden".into()));
                    }
                    if rx.data().len() >= 32 {
                        let pub_d: [u8; 32] = rx.data()[..32].try_into().unwrap();
                        let shared = x25519(private, &pub_d);
                        if !contributory(&shared) {
                            return Err(Error::Device(MSG_IMPOSTOR.into()));
                        }
                        let k = owner_key(&shared, &self.dongle_id, &self.client_id);
                        self.key = Some(k);
                        self.paired = Some(k);
                        self.phase = Phase::Challenge { rx: Chunks::default() };
                        return Ok(Step::Send(self.hello()));
                    }
                }
                (Phase::Challenge { rx }, CHALLENGE) => {
                    if !rx.push(p) {
                        return Err(Error::Transport("[autenticación] CHALLENGE fuera de orden".into()));
                    }
                    if rx.data().len() >= 16 {
                        let nonce_d: [u8; 16] = rx.data()[..16].try_into().unwrap();
                        let k = self.key.expect("clave antes de HELLO");
                        let mac = mac_c(&k, &self.dongle_id, &self.client_id, &self.nonce_c, &nonce_d);
                        self.phase = Phase::Authed { nonce_d };
                        return Ok(Step::Send(vec![crate::ble_v1::record(AUTH, &mac)]));
                    }
                }
                (Phase::Authed { nonce_d }, AUTHED) if p.len() >= 16 => {
                    let k = self.key.expect("clave");
                    let want = mac_d(&k, &self.dongle_id, &self.client_id, &self.nonce_c, nonce_d);
                    if !ct_eq(&want, &p[..16]) {
                        return Err(Error::Device(MSG_IMPOSTOR.into()));
                    }
                    let (k_cd, k_dc) = session_keys(&k, &self.nonce_c, nonce_d);
                    let displaced = p.get(16).is_some_and(|f| f & 1 != 0);
                    return Ok(Step::Done(Box::new(Authed { tx: Cipher::new(&k_cd, Dir::Cd), rx: Cipher::new(&k_dc, Dir::Dc), displaced, paired: self.paired })));
                }
                _ => {} // STATE al suscribirse, NEED_AUTH...: no cuentan
            }
        }
        Ok(Step::Wait)
    }
}

/// Datos de propiedad que añade INFO en proto 2: `(dongle_id, sec_flags)` tras el nombre. `None` = firmware sin CAP_SEC.
pub fn info_sec(info: &[u8]) -> Option<(Id, u8)> {
    if info.len() < 14 || info[0] < 2 || u16::from_le_bytes([info[4], info[5]]) & CAP_SEC == 0 {
        return None;
    }
    let at = 14 + info[13] as usize;
    let id: Id = info.get(at..at + 8)?.try_into().ok()?;
    Some((id, *info.get(at + 8)?))
}

/// Manufacturer data del anuncio (company id 0xFFFF): `['R', 'K', ver, flags, dongle_id:8]`.
pub const COMPANY_ID: u16 = 0xFFFF;

/// Lo que anuncia un dongle con firmware 1.5.0+.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Adv {
    #[serde(serialize_with = "ser_id")]
    pub dongle_id: Id,
    pub flags: u8,
}

fn ser_id<S: serde::Serializer>(id: &Id, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_str(&hex(id))
}

impl Adv {
    /// Datos del fabricante SIN el company id (btleplug los separa).
    pub fn parse(data: &[u8]) -> Option<Adv> {
        if data.len() < 12 || &data[..2] != b"RK" || data[2] < 2 {
            return None;
        }
        Some(Adv { flags: data[3], dongle_id: data[4..12].try_into().ok()? })
    }
    pub fn bytes(&self) -> Vec<u8> {
        [b"RK".as_slice(), &[2, self.flags], &self.dongle_id].concat()
    }
    pub fn pairing(&self) -> bool {
        self.flags & F_PAIRING != 0
    }
    pub fn in_use(&self) -> bool {
        self.flags & F_IN_USE != 0
    }
    pub fn has_owners(&self) -> bool {
        self.flags & F_HAS_OWNERS != 0
    }
}

/// Un propietario del dongle (EVT OWNER).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Owner {
    pub slot: u8,
    pub client_id: String,
    pub name: String,
}

impl Owner {
    /// Payload de OWNER ya reensamblado: `slot, client_id:8, nlen, nombre`.
    pub fn parse(p: &[u8]) -> Option<Owner> {
        if p.len() < 10 || p.len() != 10 + p[9] as usize {
            return None;
        }
        Some(Owner { slot: p[0], client_id: hex(&p[1..9]), name: String::from_utf8_lossy(&p[10..]).into_owned() })
    }
    pub fn line(&self) -> String {
        format!("slot={} id={} name={}", self.slot, self.client_id, self.name)
    }
    /// Línea `slot=N id=<hex> name=<nombre>` (la de `owners` por CDC y la respuesta BLE).
    pub fn from_line(l: &str) -> Option<Owner> {
        let l = l.trim();
        let slot = l.strip_prefix("slot=")?.split(' ').next()?.parse().ok()?;
        let id = l.split(" id=").nth(1)?.split(' ').next()?.to_string();
        let name = l.split_once(" name=").map(|x| x.1.to_string()).unwrap_or_default();
        Some(Owner { slot, client_id: id, name })
    }
}

/// Respuesta de `owners` (una línea por propietario) -> lista.
pub fn parse_owners(reply: &str) -> Vec<Owner> {
    reply.lines().filter_map(Owner::from_line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vectores fijos (docs/PROPIEDAD.md, «Vectores de prueba»): el firmware debe dar exactamente lo mismo.
    const MAC: [u8; 6] = [0x24, 0x6f, 0x28, 0x01, 0x02, 0x03];
    const CID: Id = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
    const PRIV_C: [u8; 32] = [0x11; 32];
    const PRIV_D: [u8; 32] = [0x22; 32];
    const NONCE_C: [u8; 16] = [0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xcb, 0xcc, 0xcd, 0xce, 0xcf];
    const NONCE_D: [u8; 16] = [0xd0, 0xd1, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xdb, 0xdc, 0xdd, 0xde, 0xdf];

    fn vectors() -> Vec<(&'static str, String)> {
        let did = dongle_id_from_mac(&MAC);
        let (pc, pd) = (public_key(&PRIV_C), public_key(&PRIV_D));
        let shared = x25519(&PRIV_C, &pd);
        let k = owner_key(&shared, &did, &CID);
        let (k_cd, k_dc) = session_keys(&k, &NONCE_C, &NONCE_D);
        // bloque 0 C->D: KEY_DOWN 0x04 ‖ KEY_UP 0x04; bloque 0 D->C: STATE 0x35 0x00 0x02
        let b_cd = Cipher::new(&k_cd, Dir::Cd).seal(&[0x01, 1, 0x04, 0x02, 1, 0x04]);
        let mut c = Cipher::new(&k_dc, Dir::Dc);
        let b_dc0 = c.seal(&[0x81, 3, 0x35, 0x00, 0x02]);
        let b_dc1 = c.seal(&[0x82, 6, 0x07, 0x00, 0x10, 0x27, 0x00, 0x00]);
        vec![
            ("dongle_id", hex(&did)),
            ("pub_c", hex(&pc)),
            ("pub_d", hex(&pd)),
            ("x25519", hex(&shared)),
            ("K", hex(&k)),
            ("mac_c", hex(&mac_c(&k, &did, &CID, &NONCE_C, &NONCE_D))),
            ("mac_d", hex(&mac_d(&k, &did, &CID, &NONCE_C, &NONCE_D))),
            ("k_cd", hex(&k_cd)),
            ("k_dc", hex(&k_dc)),
            ("nonce_dc_1", hex(&nonce(Dir::Dc, 1))),
            ("bloque_cd_0", hex(&b_cd)),
            ("bloque_dc_0", hex(&b_dc0)),
            ("bloque_dc_1", hex(&b_dc1)),
        ]
    }

    /// Imprime los vectores (`cargo test -p riotkvm-core vectores -- --nocapture`).
    #[test]
    fn vectores_fijos() {
        let v = vectors();
        for (n, h) in &v {
            println!("{n} = {h}");
        }
        let want = [
            ("dongle_id", "29f1875be5c44e65"),
            ("pub_c", "7b4e909bbe7ffe44c465a220037d608ee35897d31ef972f07f74892cb0f73f13"),
            ("pub_d", "0faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f20"),
            ("x25519", "9e004098efc091d4ec2663b4e9f5cfd4d7064571690b4bea97ab146ab9f35056"),
            ("K", "b3ddd45ff2e954098a30d1a86b7f6bb7e2c42d31ec49efedb3cddc551c422faa"),
            ("mac_c", "63b26aa104d8addfb7bda29ebcb948c6"),
            ("mac_d", "c9d51ff367426d9f52a37df0b507e36b"),
            ("k_cd", "f1bcd1891e51516000abd1ec11733e50"),
            ("k_dc", "8508a1a748d029a3e1f216d0c6b82499"),
            ("nonce_dc_1", "01010000000000000000000000"),
            ("bloque_cd_0", "ffc76e7bcf33d0cd2d3fc1300071"),
            ("bloque_dc_0", "6886df4c7601ea53a96e4d3a8e"),
            ("bloque_dc_1", "bf503c7ae8ed161b5ae7bf45964d2f49"),
        ];
        assert_eq!(v.len(), want.len());
        for ((n, h), (wn, wh)) in v.iter().zip(want) {
            assert_eq!((*n, h.as_str()), (wn, wh));
        }
        // y el apretón de manos completo con esos valores
        let did = dongle_id_from_mac(&MAC);
        let k = owner_key(&x25519(&PRIV_C, &public_key(&PRIV_D)), &did, &CID);
        let (mut h, first) = Handshake::start_with(did, CID, Some(k), None, PRIV_C, NONCE_C).unwrap();
        assert_eq!(hex(&first.concat()), format!("201100{}{}200901{}", hex(&CID), hex(&NONCE_C[..8]), hex(&NONCE_C[8..])), "HELLO en 2 trozos");
        let Step::Send(auth) = h.on_evt(&chunked(CHALLENGE, &NONCE_D)[0]).unwrap() else { panic!("AUTH") };
        assert_eq!(hex(&auth[0]), format!("2110{}", want[5].1));
        let authed = crate::ble_v1::record(AUTHED, &[unhex(want[6].1).unwrap(), vec![0]].concat());
        assert!(matches!(h.on_evt(&authed).unwrap(), Step::Done(a) if !a.displaced));
    }

    /// AES-CCM con los parámetros del contrato (nonce de 13 B, tag de 8 B): RFC 3610, paquete n.º 1.
    #[test]
    fn ccm_cumple_rfc3610() {
        use ccm::aead::{Aead, KeyInit, Payload};
        let key: [u8; 16] = unhex("c0c1c2c3c4c5c6c7c8c9cacbcccdcecf").unwrap().try_into().unwrap();
        let n: [u8; 13] = unhex("00000003020100a0a1a2a3a4a5").unwrap().try_into().unwrap();
        let aad = unhex("0001020304050607").unwrap();
        let msg = unhex("08090a0b0c0d0e0f101112131415161718191a1b1c1d1e").unwrap();
        let out = Ccm::new((&key).into()).encrypt((&n).into(), Payload { msg: &msg, aad: &aad }).unwrap();
        assert_eq!(hex(&out), "588c979a61c663d2f066d0c2c0f989806d5f6b61dac38417e8d12cfdf926e0");
    }

    #[test]
    fn x25519_es_simetrico_y_cumple_rfc7748() {
        // RFC 7748 §6.1
        let a: [u8; 32] = unhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a").unwrap().try_into().unwrap();
        let b: [u8; 32] = unhex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb").unwrap().try_into().unwrap();
        assert_eq!(hex(&public_key(&a)), "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
        assert_eq!(hex(&x25519(&a, &public_key(&b))), "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
        assert_eq!(x25519(&b, &public_key(&a)), x25519(&a, &public_key(&b)));
    }

    #[test]
    fn hkdf_cumple_rfc5869() {
        // RFC 5869, caso 1 (los primeros 32 B del OKM)
        let ikm = [0x0b; 22];
        let salt = unhex("000102030405060708090a0b0c").unwrap();
        let info = unhex("f0f1f2f3f4f5f6f7f8f9").unwrap();
        assert_eq!(hex(&hkdf32(&ikm, &salt, &info)), "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf");
    }

    #[test]
    fn ccm_cifra_descifra_y_rechaza_lo_tocado() {
        let mut a = Cipher::new(&[7; 16], Dir::Cd);
        let mut b = Cipher::new(&[7; 16], Dir::Cd);
        let x = a.seal(b"hola");
        assert_eq!(x.len(), 4 + TAG_LEN);
        assert_eq!(b.open(&x).as_deref(), Some(b"hola".as_slice()));
        // el contador avanza: el mismo bloque repetido ya no vale (repetición)
        assert!(b.open(&x).is_none());
        let mut y = a.seal(b"adios");
        y[0] ^= 1;
        assert!(b.open(&y).is_none());
        // el sentido cuenta: un bloque D->C no descifra como C->D
        let mut c = Cipher::new(&[7; 16], Dir::Dc);
        let z = c.seal(b"x");
        assert!(Cipher::new(&[7; 16], Dir::Cd).open(&z).is_none());
    }

    #[test]
    fn trozos_ida_y_vuelta() {
        let data: Vec<u8> = (0..41).collect();
        let recs = chunked(PAIR, &data);
        assert_eq!(recs.len(), 3);
        assert!(recs.iter().all(|r| r.len() <= 19), "caben con MTU 23");
        let mut c = Chunks::default();
        for r in &recs {
            assert!(c.push(&r[2..]));
        }
        assert_eq!(c.data(), data.as_slice());
        // HELLO: parte 0 = client_id + 8 B de nonce, parte 1 = 8 B
        let h = chunked(HELLO, &[CID.as_slice(), &NONCE_C].concat());
        assert_eq!(h[0][..3], [HELLO, 17, 0]);
        assert_eq!(h[1][..3], [HELLO, 9, 1]);
        // fuera de orden: se descarta
        let mut c = Chunks::default();
        assert!(!c.push(&recs[1][2..]));
    }

    #[test]
    fn anuncio_info_y_propietarios() {
        let a = Adv { dongle_id: CID, flags: F_PAIRING | F_HAS_OWNERS };
        assert_eq!(Adv::parse(&a.bytes()), Some(a));
        assert!(a.pairing() && !a.in_use() && a.has_owners());
        assert_eq!(Adv::parse(b"RK\x01\x00abcdefgh"), None, "versión 1 no existe");
        let o = Owner { slot: 2, client_id: hex(&CID), name: "portátil de Quim".into() };
        assert_eq!(Owner::from_line(&o.line()), Some(o.clone()));
        let mut p = vec![2];
        p.extend_from_slice(&CID);
        p.push(o.name.len() as u8);
        p.extend_from_slice(o.name.as_bytes());
        assert_eq!(Owner::parse(&p), Some(o));
        assert_eq!(host_name(Some("un-nombre-larguísimo-de-equipo-de-pruebas")).len(), 24);
        assert_eq!(host_name(Some("mac.local")), "mac");
    }

    #[test]
    fn emparejar_rechaza_clave_de_orden_bajo() {
        let (mut h, _) = Handshake::start_with(CID, CID, None, Some("equipo"), PRIV_C, NONCE_C).unwrap();
        // pub_d = 0 (punto de orden bajo): el secreto X25519 sale nulo y no se acepta como clave de propietario
        let mut r = Ok(Step::Wait);
        for rec in chunked(PAIR_OK, &[0u8; 32]) {
            r = h.on_evt(&rec);
        }
        assert!(matches!(r, Err(Error::Device(m)) if m == MSG_IMPOSTOR));
    }
}
