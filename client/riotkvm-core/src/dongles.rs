//! Dongles emparejados con este equipo (docs/PROPIEDAD.md, «Cliente»): `<state_dir>/client_id` y
//! `<state_dir>/dongles.json`, ambos con permisos 0600. Los comparten la GUI, la CLI y el MCP.
//!
//! También la elección del dongle al escanear ([`choose`]): solo los propios, el recordado primero; un firmware
//! antiguo (sin manufacturer data) se sigue aceptando como hasta ahora.

use crate::error::{Error, Result};
use crate::sec::{self, Adv, Id, Key};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Un dongle emparejado. `Debug` no muestra la clave (para que no acabe en un log).
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub name: String,
    /// Clave de propietario `K` (base64, 32 B).
    pub key: String,
    pub paired_at: String,
    /// Identificadores del sistema (btleplug) con los que se ha visto.
    #[serde(default)]
    pub ble: Vec<String>,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry").field("name", &self.name).field("key", &"<oculta>").field("paired_at", &self.paired_at).field("ble", &self.ble).finish()
    }
}

impl Entry {
    pub fn key_bytes(&self) -> Option<Key> {
        b64_decode(&self.key)?.try_into().ok()
    }
}

/// Almacén de dongles emparejados. Sin `dir` vive solo en memoria (simulador, pruebas).
#[derive(Debug, Clone)]
pub struct Store {
    dir: Option<PathBuf>,
    pub client_id: Id,
    pub map: BTreeMap<String, Entry>,
}

/// Almacén compartido entre el hilo BLE y la interfaz.
pub type Keyring = Arc<Mutex<Store>>;

const FILE: &str = "dongles.json";
const CLIENT_ID: &str = "client_id";

impl Store {
    /// El del directorio de estado (lo crea si hace falta, con un `client_id` nuevo). Sin directorio: en memoria.
    pub fn open() -> Store {
        match crate::config::state_dir() {
            Some(d) => Store::open_in(&d),
            None => Store::memory(),
        }
    }

    pub fn open_in(dir: &Path) -> Store {
        let client_id = load_client_id(dir).unwrap_or_else(|| {
            let id = sec::random::<8>();
            let _ = write_private(&dir.join(CLIENT_ID), sec::hex(&id).as_bytes());
            id
        });
        let map = std::fs::read_to_string(dir.join(FILE)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        Store { dir: Some(dir.to_path_buf()), client_id, map }
    }

    /// Solo en memoria, con un `client_id` aleatorio.
    pub fn memory() -> Store {
        Store { dir: None, client_id: sec::random(), map: BTreeMap::new() }
    }

    pub fn shared(self) -> Keyring {
        Arc::new(Mutex::new(self))
    }

    /// Vuelve a leer el fichero (otro proceso pudo emparejar u olvidar).
    pub fn reload(&mut self) {
        if let Some(d) = &self.dir {
            if let Some(m) = std::fs::read_to_string(d.join(FILE)).ok().and_then(|s| serde_json::from_str(&s).ok()) {
                self.map = m;
            }
        }
    }

    fn save(&self) -> Result<()> {
        let Some(d) = &self.dir else { return Ok(()) };
        let s = serde_json::to_string_pretty(&self.map).map_err(|e| Error::Transport(e.to_string()))?;
        write_private(&d.join(FILE), s.as_bytes()).map_err(|e| Error::Transport(format!("no se pudo guardar {}: {e}", d.join(FILE).display())))
    }

    pub fn list(&self) -> Vec<(String, Entry)> {
        self.map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    pub fn get(&self, dongle_id: &str) -> Option<&Entry> {
        self.map.get(dongle_id)
    }

    pub fn key(&self, dongle_id: &Id) -> Option<Key> {
        self.map.get(&sec::hex(dongle_id))?.key_bytes()
    }

    /// Cambia la lista partiendo de lo que hay en disco (otro proceso, la GUI, la CLI o el MCP, pudo emparejar u
    /// olvidar mientras tanto: guardar la copia en memoria tal cual le borraría lo suyo). Guarda si `f` devuelve true.
    fn update(&mut self, f: impl FnOnce(&mut BTreeMap<String, Entry>) -> bool) -> Result<bool> {
        self.reload();
        let changed = f(&mut self.map);
        if changed {
            self.save()?;
        }
        Ok(changed)
    }

    /// Añade (o sustituye, si se vuelve a emparejar) un dongle.
    pub fn add(&mut self, dongle_id: &Id, name: &str, key: &Key, ble: Option<&str>) -> Result<()> {
        let id = sec::hex(dongle_id);
        self.update(|m| {
            let mut ble_ids = m.get(&id).map(|e| e.ble.clone()).unwrap_or_default();
            if let Some(b) = ble {
                if !ble_ids.iter().any(|x| x == b) {
                    ble_ids.push(b.into());
                }
            }
            m.insert(id, Entry { name: name.into(), key: b64_encode(key), paired_at: now_iso(), ble: ble_ids });
            true
        })
        .map(drop)
    }

    /// Recuerda con qué identificador del sistema se ha visto (para preferirlo al reconectar).
    pub fn seen_as(&mut self, dongle_id: &Id, ble: &str) {
        let id = sec::hex(dongle_id);
        // solo si hace falta: no se lee el disco en cada conexión
        if self.map.get(&id).is_some_and(|e| e.ble.iter().any(|x| x == ble)) {
            return;
        }
        let _ = self.update(|m| match m.get_mut(&id) {
            Some(e) if !e.ble.iter().any(|x| x == ble) => {
                e.ble.push(ble.into());
                true
            }
            _ => false,
        });
    }

    /// Olvida un dongle. `false` = no estaba.
    pub fn forget(&mut self, dongle_id: &str) -> Result<bool> {
        let id = dongle_id.to_ascii_lowercase();
        self.update(|m| m.remove(&id).is_some())
    }

    pub fn rename(&mut self, dongle_id: &str, name: &str) -> Result<bool> {
        let id = dongle_id.to_ascii_lowercase();
        self.update(|m| match m.get_mut(&id) {
            Some(e) => {
                e.name = name.trim().into();
                true
            }
            None => false,
        })
    }

    /// Busca por id completo, prefijo del id o nombre (sin distinguir mayúsculas).
    pub fn find(&self, what: &str) -> Option<String> {
        let w = what.trim().to_ascii_lowercase();
        if self.map.contains_key(&w) {
            return Some(w);
        }
        let hits: Vec<&String> = self.map.iter().filter(|(k, e)| (w.len() >= 4 && k.starts_with(&w)) || e.name.to_ascii_lowercase() == w).map(|(k, _)| k).collect();
        (hits.len() == 1).then(|| hits[0].clone())
    }
}

fn load_client_id(dir: &Path) -> Option<Id> {
    sec::parse_id(&std::fs::read_to_string(dir.join(CLIENT_ID)).ok()?)
}

/// Escribe con permisos 0600 (por un temporal y renombrado: nunca queda a medias). El temporal lleva el pid y un
/// contador: dos procesos (GUI y CLI) guardando a la vez no se pisan el temporal. El directorio, si hay que crearlo,
/// nace 0700.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static SEQ: AtomicU32 = AtomicU32::new(0);
    if let Some(d) = path.parent() {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(d)?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.{}.{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let r = (|| {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        use std::io::Write;
        let mut f = o.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

// ---- base64 (estándar, con relleno) ----

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(b: &[u8]) -> String {
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim().trim_end_matches('=');
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for ch in s.bytes() {
        let v = B64.iter().position(|&c| c == ch)? as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Fecha y hora UTC en ISO 8601 (`2026-12-30T10:00:00Z`).
pub fn now_iso() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    iso(secs)
}

fn iso(secs: u64) -> String {
    let (days, rem) = ((secs / 86400) as i64, secs % 86400);
    // días civiles desde 1970-01-01 (algoritmo de Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

// ---- lo que se ve al escanear ----

/// Estado de un dongle visto, según su anuncio y el almacén.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Standing {
    /// Emparejado con este equipo y libre.
    Mine,
    /// Emparejado con este equipo y conectado aquí.
    Connected,
    /// Emparejado con este equipo, pero lo usa otro propietario.
    InUse,
    /// En modo emparejamiento (y no es nuestro).
    Pairing,
    /// De otro: no está emparejado con este equipo.
    Foreign,
    /// Firmware anterior a 1.5.0: sin propietarios ni cifrado.
    Legacy,
}

impl Standing {
    pub fn name(self) -> &'static str {
        match self {
            Standing::Mine => "tuyo",
            Standing::Connected => "conectado",
            Standing::InUse => "en uso por otro equipo",
            Standing::Pairing => "para emparejar",
            Standing::Foreign => "de otro",
            Standing::Legacy => "firmware antiguo",
        }
    }
}

/// Clasifica un anuncio. `connected` = el dongle de la conexión actual (por `dongle_id`).
pub fn standing(adv: Option<&Adv>, store: &Store, connected: Option<&Id>) -> Standing {
    let Some(a) = adv else { return Standing::Legacy };
    let mine = store.map.contains_key(&sec::hex(&a.dongle_id));
    match () {
        _ if mine && connected == Some(&a.dongle_id) => Standing::Connected,
        _ if mine && a.in_use() => Standing::InUse,
        _ if mine => Standing::Mine,
        _ if a.pairing() => Standing::Pairing,
        _ => Standing::Foreign,
    }
}

/// Candidato al escanear.
#[derive(Debug, Clone)]
pub struct Cand {
    /// Identificador del sistema.
    pub sys: String,
    pub rssi: i16,
    pub adv: Option<Adv>,
}

/// Qué dongle quiere este cliente.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prefs {
    /// Uno concreto (`dongle_id` en hex). `None` = automático.
    pub target: Option<String>,
    /// Quitárselo a otro propietario si lo está usando.
    pub take: bool,
    /// Emparejar este (`dongle_id` en hex, o `*` = el que esté en emparejamiento) antes de autenticar.
    pub pair: Option<String>,
}

/// Elige candidato. `remembered` = identificador del sistema del último dongle conectado.
pub fn choose(cands: &[Cand], store: &Store, prefs: &Prefs, remembered: Option<&str>) -> Result<usize> {
    let id_of = |c: &Cand| c.adv.map(|a| sec::hex(&a.dongle_id));
    let best = |idx: Vec<usize>| -> Option<usize> {
        idx.into_iter().max_by_key(|&i| {
            let c = &cands[i];
            let mem = remembered == Some(c.sys.as_str()) || id_of(c).and_then(|d| store.get(&d)).is_some_and(|e| remembered.is_some_and(|r| e.ble.iter().any(|b| b == r)));
            (mem, c.rssi)
        })
    };
    if let Some(p) = &prefs.pair {
        let hits: Vec<usize> = (0..cands.len()).filter(|&i| cands[i].adv.is_some_and(|a| p == "*" && a.pairing() || id_of(&cands[i]).as_deref() == Some(p.as_str()))).collect();
        if hits.is_empty() {
            let legacy = cands.iter().any(|c| c.adv.is_none());
            return Err(Error::DeviceNotFound(if p == "*" {
                if legacy { "[no-emparejando] el dongle que se ve tiene firmware antiguo (sin propietarios): actualízalo para emparejarlo" } else { MSG_NONE_PAIRING }.into()
            } else {
                format!("[sin-dongle] no se ve el dongle {p}")
            }));
        }
        let pick = best(hits).unwrap();
        if !cands[pick].adv.is_some_and(|a| a.pairing()) {
            return Err(Error::Device(sec::MSG_NOT_PAIRING.into()));
        }
        return Ok(pick);
    }
    if let Some(t) = &prefs.target {
        let Some(i) = best((0..cands.len()).filter(|&i| id_of(&cands[i]).as_deref() == Some(t.as_str())).collect()) else {
            return Err(Error::DeviceNotFound(format!("[sin-dongle] no se ve el dongle {t}: ¿está cerca y con luz?")));
        };
        let a = cands[i].adv.unwrap();
        if store.key(&a.dongle_id).is_none() {
            return Err(Error::DeviceNotFound(sec::MSG_NOT_OWNER.into()));
        }
        if a.in_use() && !prefs.take {
            return Err(Error::DeviceNotFound(sec::MSG_IN_USE.into()));
        }
        return Ok(i);
    }
    let mine: Vec<usize> = (0..cands.len()).filter(|&i| cands[i].adv.is_some_and(|a| store.key(&a.dongle_id).is_some() && (prefs.take || !a.in_use()))).collect();
    if let Some(i) = best(mine) {
        return Ok(i);
    }
    if let Some(i) = best((0..cands.len()).filter(|&i| cands[i].adv.is_none()).collect()) {
        return Ok(i);
    }
    let any = |f: &dyn Fn(&Adv) -> bool| cands.iter().any(|c| c.adv.as_ref().is_some_and(f));
    Err(Error::DeviceNotFound(
        if any(&|a| store.key(&a.dongle_id).is_some() && a.in_use()) {
            sec::MSG_IN_USE
        } else if any(&|a| a.pairing()) {
            MSG_PAIRING_SEEN
        } else if !cands.is_empty() {
            sec::MSG_NOT_OWNER
        } else {
            MSG_NONE
        }
        .into(),
    ))
}

pub const MSG_NONE: &str = "no aparece ningún RiotKVM por Bluetooth: ¿está enchufado y con luz?";
pub const MSG_PAIRING_SEEN: &str = "[para-emparejar] hay un dongle esperando a emparejarse y ninguno tuyo: riotkvm pair (o Emparejar en la pestaña Dongles)";
const MSG_NONE_PAIRING: &str = "[no-emparejando] ningún dongle cercano está en modo emparejamiento: mantén BOOT 2,5 s (la pantalla lo indica)";

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("riotkvm-dongles-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn almacen_persistente_con_permisos_0600() {
        let d = tmp("store");
        let mut s = Store::open_in(&d);
        let cid = s.client_id;
        assert_eq!(Store::open_in(&d).client_id, cid, "client_id estable");
        let id = [1, 2, 3, 4, 5, 6, 7, 8];
        s.add(&id, "Rack-3", &[9; 32], Some("sys-a")).unwrap();
        s.seen_as(&id, "sys-b");
        let r = Store::open_in(&d);
        let e = r.get("0102030405060708").unwrap();
        assert_eq!((e.name.as_str(), e.ble.len()), ("Rack-3", 2));
        assert_eq!(r.key(&id), Some([9; 32]));
        assert!(e.paired_at.ends_with('Z') && e.paired_at.len() == 20, "{}", e.paired_at);
        assert_eq!(r.find("rack-3").as_deref(), Some("0102030405060708"));
        assert_eq!(r.find("0102").as_deref(), Some("0102030405060708"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in [FILE, CLIENT_ID] {
                assert_eq!(std::fs::metadata(d.join(f)).unwrap().permissions().mode() & 0o777, 0o600, "{f}");
            }
        }
        let mut s = Store::open_in(&d);
        assert!(s.rename("0102030405060708", "Rack 4").unwrap());
        assert!(s.forget("0102030405060708").unwrap());
        assert!(!s.forget("0102030405060708").unwrap());
        assert!(Store::open_in(&d).map.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn base64_e_iso() {
        for n in 0..40 {
            let v: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(b64_decode(&b64_encode(&v)).unwrap(), v);
        }
        assert_eq!(b64_encode(b"riot"), "cmlvdA==");
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_798_632_000), "2026-12-30T12:00:00Z");
    }

    #[test]
    fn eleccion_solo_propios_y_el_recordado_primero() {
        let mut st = Store::memory();
        let (a, b, c) = ([1u8; 8], [2u8; 8], [3u8; 8]);
        st.add(&a, "A", &[1; 32], Some("sys-a")).unwrap();
        st.add(&b, "B", &[2; 32], None).unwrap();
        let adv = |id: Id, flags: u8| Some(Adv { dongle_id: id, flags });
        let cands = vec![
            Cand { sys: "sys-c".into(), rssi: -30, adv: adv(c, sec::F_PAIRING) },
            Cand { sys: "sys-a".into(), rssi: -80, adv: adv(a, sec::F_HAS_OWNERS) },
            Cand { sys: "sys-b".into(), rssi: -50, adv: adv(b, sec::F_HAS_OWNERS) },
        ];
        let p = Prefs::default();
        assert_eq!(choose(&cands, &st, &p, None).unwrap(), 2, "el propio más fuerte; nunca el ajeno");
        assert_eq!(choose(&cands, &st, &p, Some("sys-a")).unwrap(), 1, "el recordado manda");
        // el que está en uso por otro no se coge solo
        let busy = vec![Cand { sys: "sys-b".into(), rssi: -50, adv: adv(b, sec::F_HAS_OWNERS | sec::F_IN_USE) }];
        let e = choose(&busy, &st, &p, None).unwrap_err();
        assert!(e.message().starts_with("[ocupado]"), "{e}");
        assert_eq!(choose(&busy, &st, &Prefs { take: true, ..p.clone() }, None).unwrap(), 0);
        // solo ajenos: [no-propietario]; uno en emparejamiento: [para-emparejar]
        let foreign = vec![Cand { sys: "x".into(), rssi: -40, adv: adv(c, sec::F_HAS_OWNERS) }];
        assert!(choose(&foreign, &st, &p, None).unwrap_err().message().starts_with("[no-propietario]"));
        assert!(choose(&cands[..1], &st, &p, None).unwrap_err().message().starts_with("[para-emparejar]"));
        // firmware antiguo: como siempre
        let legacy = vec![cands[0].clone(), Cand { sys: "old".into(), rssi: -90, adv: None }];
        assert_eq!(choose(&legacy, &st, &p, None).unwrap(), 1);
        // emparejar: el que esté en emparejamiento; uno concreto que no lo está -> [no-emparejando]
        assert_eq!(choose(&cands, &st, &Prefs { pair: Some("*".into()), ..p.clone() }, None).unwrap(), 0);
        let e = choose(&cands, &st, &Prefs { pair: Some(sec::hex(&a)), ..p.clone() }, None).unwrap_err();
        assert!(e.message().starts_with("[no-emparejando]"), "{e}");
        // uno concreto
        assert_eq!(choose(&cands, &st, &Prefs { target: Some(sec::hex(&a)), ..p.clone() }, None).unwrap(), 1);
        assert!(choose(&cands, &st, &Prefs { target: Some(sec::hex(&c)), ..p }, None).unwrap_err().message().starts_with("[no-propietario]"));
        // clasificación para la lista
        assert_eq!(standing(cands[1].adv.as_ref(), &st, Some(&a)), Standing::Connected);
        assert_eq!(standing(cands[2].adv.as_ref(), &st, Some(&a)), Standing::Mine);
        assert_eq!(standing(cands[0].adv.as_ref(), &st, None), Standing::Pairing);
        assert_eq!(standing(busy[0].adv.as_ref(), &st, None), Standing::InUse);
        assert_eq!(standing(foreign[0].adv.as_ref(), &st, None), Standing::Foreign);
        assert_eq!(standing(None, &st, None), Standing::Legacy);
    }

    #[test]
    fn dos_procesos_no_se_borran_lo_emparejado_y_debug_sin_clave() {
        let d = tmp("dos");
        let (mut gui, mut cli) = (Store::open_in(&d), Store::open_in(&d));
        cli.add(&[1; 8], "A", &[1; 32], None).unwrap();
        gui.add(&[2; 8], "B", &[2; 32], Some("sys-b")).unwrap();
        gui.seen_as(&[1; 8], "sys-a");
        let r = Store::open_in(&d);
        assert_eq!(r.map.len(), 2, "lo emparejado por otro proceso no se pierde");
        assert_eq!(r.get("0101010101010101").unwrap().ble, ["sys-a"]);
        let dbg = format!("{r:?}");
        assert!(!dbg.contains(&b64_encode(&[1; 32])) && dbg.contains("<oculta>"), "{dbg}");
        assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
        let _ = std::fs::remove_dir_all(&d);
    }
}
