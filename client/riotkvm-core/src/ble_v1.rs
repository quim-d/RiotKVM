//! Codec "BLE v1" (docs/PROTOCOL.md, sección "BLE v1 (etapa 2) - CONTRATO").
//!
//! Traduce las órdenes de texto de alto nivel que ya emite `Kvm` (`kd`, `ku`, `kall`, `mm`, `ma`, `mbr`, `mba`,
//! `status`, `info`, `type`) a registros `[op][len][payload]` concatenables (LE), y decodifica EVT
//! (STATE, PONG, ERR) al formato de texto del CDC para reutilizar el análisis existente.

use crate::error::{Error, Result};
use crate::protocol::parse_int0;
use crate::transport::ble::{Action, Codec, Decoded, Encoded};

pub const PROTO_VERSION: u8 = 1;
/// Protocolo con propietarios y cifrado (firmware 1.5.0, docs/PROPIEDAD.md). El cliente acepta 1 (en claro, con aviso) y 2.
pub const PROTO_SEC: u8 = 2;
/// Secuencia del PING que marca el final de la lista de OWNER (el dongle no manda un fin de lista).
pub const OWNERS_END_SEQ: u16 = 0xFFFF;

// CMD
pub const KEY_DOWN: u8 = 0x01;
pub const KEY_UP: u8 = 0x02;
pub const RELEASE_ALL: u8 = 0x03;
pub const MOUSE_REL: u8 = 0x04;
pub const MOUSE_ABS: u8 = 0x05;
pub const BUTTONS_REL: u8 = 0x06;
pub const BUTTONS_ABS: u8 = 0x07;
pub const WHEEL: u8 = 0x08;
pub const PING: u8 = 0x10;
pub const GET_STATE: u8 = 0x11;
pub const SET_MODE: u8 = 0x12;
/// Luz (firmware 1.2.0+): `mode, r, g, b, bright`. Ver [`crate::led`].
pub const SET_LED: u8 = 0x13;
/// Nombre del dongle (firmware 1.3.0+): `n, nombre`. Ver [`crate::name`].
pub const SET_NAME: u8 = 0x14;
/// Barrera (firmware 1.4.0+): `seq`. El dongle responde SYNCED cuando el PC ha recogido todo lo anterior.
pub const SYNC: u8 = 0x15;
/// Contadores (firmware con caps bit9): payload vacío = leer, `[1]` = poner a cero. Responde con 3 EVT STATS.
pub const GET_STATS: u8 = 0x16;
// EVT
pub const STATE: u8 = 0x81;
pub const PONG: u8 = 0x82;
pub const ERR: u8 = 0x83;
pub const SYNCED: u8 = 0x84;
/// Una página de contadores: `page:u8` + 4 × u32 (cabe con MTU 23).
pub const STATS: u8 = 0x85;
/// Bit de `caps` (INFO) que anuncia SYNC.
pub const CAP_SYNC: u16 = 0x100;
/// Bit de `caps` (INFO) que anuncia GET_STATS.
pub const CAP_STATS: u16 = 0x200;
/// Nombres de los contadores de las páginas 0, 1 y 2 de EVT STATS (en el orden del payload).
pub const STATS_NAMES: [[&str; 4]; 3] = [
    ["kbd_n", "kbd_fail", "rel_n", "rel_fail"],
    ["abs_n", "abs_fail", "busy_drop", "boot_drop"],
    ["ble_rec", "ble_drop", "ble_bad", "ble_conn"],
];
const STATS_OLD_FW: &str = "el firmware del dongle no da contadores por BLE (es anterior a GET_STATS): actualízalo, o usa -p COMx con el dongle enchufado a este equipo";

/// Un registro `[op][len][payload]`.
pub fn record(op: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(2 + payload.len());
    v.push(op);
    v.push(payload.len() as u8);
    v.extend_from_slice(payload);
    v
}

/// Separa una escritura/notificación en registros. Un registro que excede el final corta el resto
/// (igual que el firmware: `MALFORMED`); devuelve también si hubo truncado.
pub fn split_records(buf: &[u8]) -> (Vec<(u8, &[u8])>, bool) {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 <= buf.len() {
        let (op, len) = (buf[i], buf[i + 1] as usize);
        if i + 2 + len > buf.len() {
            return (out, true);
        }
        out.push((op, &buf[i + 2..i + 2 + len]));
        i += 2 + len;
    }
    (out, i != buf.len())
}

pub fn err_name(code: u8) -> &'static str {
    match code {
        1 => "busy",
        2 => "range",
        3 => "unknownop",
        4 => "malformed",
        5 => "nohost",
        6 => "nohid",
        7 => "bootproto",
        8 => "rollover",
        9 => "notowner",
        10 => "notpairing",
        11 => "full",
        12 => "auth",
        _ => "desconocido",
    }
}

fn err_hint(code: u8) -> &'static str {
    match code {
        1 => " (endpoint USB ocupado o servidor suspendido: el informe se perdió)",
        5 => " (el servidor no ha enumerado el dongle: ¿USB conectado y servidor encendido?)",
        6 => " (el modo USB actual no tiene HID: cambia a modo B o C)",
        7 => " (el servidor está en protocolo de arranque/BIOS: el ratón no está disponible; usa el teclado)",
        8 => " (más de 6 teclas pulsadas a la vez)",
        _ => "",
    }
}

pub fn mode_letter(m: u8) -> char {
    match m {
        0 => 'A',
        1 => 'B',
        2 => 'C',
        _ => '?',
    }
}

/// STATE (`flags, leds, mode`) -> línea de texto estilo `status` del CDC.
pub fn state_text(flags: u8, leds: u8, mode: u8) -> String {
    let b = |bit: u8| (flags >> bit) & 1;
    let hidready = b(0) & b(4);
    format!(
        "host={} leds=0x{:02x} hidready={} susp={} proto={} sd={} mode={}",
        b(0),
        leds,
        hidready,
        b(1),
        if b(3) == 1 { "boot" } else { "report" },
        b(2),
        mode_letter(mode)
    )
}

/// INFO (8 bytes; 13 con la luz desde 1.2.0; 14+n con el nombre desde 1.3.0) -> texto legible (`led=` y `name=` solo si
/// el firmware los envía). `fw=X.Y.Z` con el patch del byte [6] (0 en firmwares que no lo envían);
/// la versión estructurada sale de [`crate::FwVersion::from_info`] o de `FwVersion::from_info_reply`.
pub fn info_text(b: &[u8]) -> String {
    if b.len() < 6 {
        return format!("info ilegible ({} bytes)", b.len());
    }
    let caps = u16::from_le_bytes([b[4], b[5]]);
    let names = ["teclado", "raton-rel", "raton-abs", "msc/sd", "set-mode", "ping", "luz", "nombre", "confirma", "stats", "propietarios"];
    let c: Vec<&str> = names.iter().enumerate().filter(|(i, _)| caps & (1 << i) != 0).map(|(_, n)| *n).collect();
    let fw = crate::FwVersion::from_info(b).expect("len >= 6");
    let led = crate::Led::from_info_bytes(b).map(|l| format!(" led={l}")).unwrap_or_default();
    let name = crate::name::from_info_bytes(b).map(|n| format!(" name={n}")).unwrap_or_default();
    let sec = crate::sec::info_sec(b).map(|(id, f)| format!(" id={} owners={} pairing={}", crate::sec::hex(&id), (f & crate::sec::F_HAS_OWNERS != 0) as u8, (f & crate::sec::F_PAIRING != 0) as u8)).unwrap_or_default();
    format!("proto={} fw={} mode={} caps={}{led}{name}{sec}", b[0], fw, mode_letter(b[3]), c.join(","))
}

fn num(it: &mut std::str::SplitWhitespace, name: &str) -> Result<i64> {
    let t = it.next().ok_or_else(|| Error::Usage(format!("falta {name}")))?;
    parse_int0(t).ok_or_else(|| Error::Usage(format!("{name} no es un entero: {t}")))
}

#[derive(Default)]
pub struct BleV1 {
    /// Páginas de EVT STATS recibidas hasta ahora.
    stats: [Option<[u32; 4]>; 3],
    /// Lista de propietarios en curso (tras `owners`, hasta el PONG de fin).
    owners: Option<Vec<crate::sec::Owner>>,
    owner_chunks: crate::sec::Chunks,
}

impl BleV1 {
    pub fn new() -> BleV1 {
        BleV1::default()
    }
}


/// Un registro que se puede fusionar con el siguiente (movimiento de ratón).
fn merge_records(a: &[u8], b: &[u8]) -> Option<Vec<u8>> {
    if a.len() < 2 || b.len() < 2 || a[0] != b[0] {
        return None;
    }
    match a[0] {
        // absoluto: gana el último destino; la rueda se suma si cabe
        MOUSE_ABS if a.len() == 6 && b.len() == 6 || a.len() == 8 && b.len() == 8 => {
            if a.len() == 8 {
                let w = (a[6] as i8 as i16 + b[6] as i8 as i16).clamp(-127, 127) as i8;
                let p = (a[7] as i8 as i16 + b[7] as i8 as i16).clamp(-127, 127) as i8;
                let mut m = b.to_vec();
                m[6] = w as u8;
                m[7] = p as u8;
                Some(m)
            } else {
                Some(b.to_vec())
            }
        }
        MOUSE_REL if a.len() == b.len() && (a.len() == 4 || a.len() == 6) => {
            let sum = |i: usize| a[i] as i8 as i16 + b[i] as i8 as i16;
            let (dx, dy) = (sum(2), sum(3));
            if !(-127..=127).contains(&dx) || !(-127..=127).contains(&dy) {
                return None;
            }
            let mut m = a.to_vec();
            m[2] = dx as i8 as u8;
            m[3] = dy as i8 as u8;
            if a.len() == 6 {
                let (w, p) = (sum(4), sum(5));
                if !(-127..=127).contains(&w) || !(-127..=127).contains(&p) {
                    return None;
                }
                m[4] = w as i8 as u8;
                m[5] = p as i8 as u8;
            }
            Some(m)
        }
        _ => None,
    }
}

/// Contadores de EVT STATS como texto `clave=valor` (como el `stats` del CDC).
pub fn stats_text(pages: &[[u32; 4]; 3]) -> String {
    STATS_NAMES.iter().zip(pages).flat_map(|(n, v)| n.iter().zip(v).map(|(n, v)| format!("{n}={v}"))).collect::<Vec<_>>().join(" ")
}

impl Codec for BleV1 {
    fn name(&self) -> &str {
        "BLE v1"
    }

    fn encode(&mut self, line: &str) -> Result<Encoded> {
        let line = line.trim();
        let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
        let mut it = rest.split_whitespace();
        let one = |op: u8, payload: &[u8]| Ok(Encoded { action: Action::Frames(vec![record(op, payload)]), reply: false });
        match cmd {
            "kd" | "ku" => {
                let u = num(&mut it, "uso")?;
                if !((1..=0xA4).contains(&u) || (0xE0..=0xE7).contains(&u)) {
                    return Err(Error::Usage(format!("uso HID fuera de rango: {u}")));
                }
                one(if cmd == "kd" { KEY_DOWN } else { KEY_UP }, &[u as u8])
            }
            "kall" => one(RELEASE_ALL, &[]),
            "mm" => {
                let (dx, dy) = (num(&mut it, "dx")?, num(&mut it, "dy")?);
                let w = it.next().and_then(parse_int0).unwrap_or(0);
                let c = |v: i64| v.clamp(-127, 127) as i8 as u8;
                if w != 0 {
                    one(MOUSE_REL, &[c(dx), c(dy), c(w), 0])
                } else {
                    one(MOUSE_REL, &[c(dx), c(dy)])
                }
            }
            "ma" => {
                let (x, y) = (num(&mut it, "x")?.clamp(0, 32767) as u16, num(&mut it, "y")?.clamp(0, 32767) as u16);
                let w = it.next().and_then(parse_int0).unwrap_or(0).clamp(-127, 127) as i8 as u8;
                let mut p = Vec::with_capacity(6);
                p.extend_from_slice(&x.to_le_bytes());
                p.extend_from_slice(&y.to_le_bytes());
                if w != 0 {
                    p.extend_from_slice(&[w, 0]);
                }
                one(MOUSE_ABS, &p)
            }
            "mbr" | "mba" => {
                let m = num(&mut it, "máscara")?;
                one(if cmd == "mbr" { BUTTONS_REL } else { BUTTONS_ABS }, &[m as u8])
            }
            "status" => Ok(Encoded { action: Action::Frames(vec![record(GET_STATE, &[])]), reply: true }),
            "info" => Ok(Encoded { action: Action::ReadInfo, reply: true }),
            "type" => {
                // el CDC escribe con layout US fijo; aquí se expande a KEY_DOWN/KEY_UP con el mismo layout
                let text = rest;
                let layout = crate::layouts::get_layout("us")?;
                let mut frames = Vec::new();
                for (usage, mods) in layout.text_strokes(text)? {
                    let mu = crate::keys::mods_to_usages(mods);
                    for m in &mu {
                        frames.push(record(KEY_DOWN, &[*m as u8]));
                    }
                    frames.push(record(KEY_DOWN, &[usage as u8]));
                    frames.push(record(KEY_UP, &[usage as u8]));
                    for m in mu.iter().rev() {
                        frames.push(record(KEY_UP, &[*m as u8]));
                    }
                }
                Ok(Encoded { action: Action::Frames(frames), reply: false })
            }
            "mode" => {
                let m = match rest.trim().to_ascii_uppercase().as_str() {
                    "A" | "0" => 0,
                    "B" | "1" => 1,
                    "C" | "2" => 2,
                    o => return Err(Error::Usage(format!("modo desconocido {o:?}: usa A, B o C"))),
                };
                one(SET_MODE, &[m])
            }
            "led" => {
                let l = crate::Led::parse(rest)?;
                one(SET_LED, &l.payload())
            }
            "name" => one(SET_NAME, &crate::name::payload(&crate::name::validate(rest)?)),
            "stats" => {
                self.stats = Default::default();
                let reset = rest.trim() == "reset";
                Ok(Encoded { action: Action::Frames(vec![record(GET_STATS, if reset { &[1] } else { &[] })]), reply: true })
            }
            "owners" => {
                // OWNERS y un PING de fin: el dongle contesta en orden, así que el PONG cierra la lista
                self.owners = Some(Vec::new());
                self.owner_chunks.clear();
                let f = [record(crate::sec::OWNERS, &[]), record(PING, &OWNERS_END_SEQ.to_le_bytes())].concat();
                Ok(Encoded { action: Action::Frames(vec![f]), reply: true })
            }
            "forget" => {
                let slot = match rest.trim() {
                    "me" | "yo" => 0xFF,
                    s => match s.parse::<u8>() {
                        Ok(n) if (n as usize) < crate::sec::MAX_OWNERS => n,
                        _ => return Err(Error::Usage(format!("forget: hueco 0..3 o «me», no {s:?}"))),
                    },
                };
                one(crate::sec::FORGET, &[slot])
            }
            "bootloader" => Err(Error::Usage(format!("'{cmd}' solo existe por CDC (serie): usa -p COMx"))),
            other => Err(Error::Usage(format!("orden desconocida para BLE: {other:?}"))),
        }
    }

    fn decode(&mut self, evt: &[u8]) -> Vec<Decoded> {
        let (recs, _) = split_records(evt);
        let mut out = Vec::new();
        for (op, p) in recs {
            match (op, p.len()) {
                (STATE, 3) => {
                    let t = state_text(p[0], p[1], p[2]);
                    out.push(Decoded::Reply(t.clone())); // por si alguien esperaba GET_STATE
                    out.push(Decoded::Status(t));
                }
                (PONG, 6) if self.owners.is_some() && u16::from_le_bytes([p[0], p[1]]) == OWNERS_END_SEQ => {
                    let list = self.owners.take().unwrap_or_default();
                    out.push(Decoded::Reply(list.iter().map(|o| o.line()).collect::<Vec<_>>().join("\n")));
                }
                (PONG, 6) => out.push(Decoded::Pong { seq: u16::from_le_bytes([p[0], p[1]]) as u32 }),
                (crate::sec::OWNER, _) => {
                    // siempre en trozos `[parte][1..16 B]` (el firmware los ajusta a la MTU); acaba al tener 10 + nlen
                    if self.owner_chunks.push(p) {
                        let d = self.owner_chunks.data();
                        if d.len() >= 10 && d.len() >= 10 + d[9] as usize {
                            let o = crate::sec::Owner::parse(&d[..10 + d[9] as usize]);
                            self.owner_chunks.clear();
                            if let (Some(o), Some(l)) = (o, self.owners.as_mut()) {
                                l.push(o);
                            }
                        }
                    }
                }
                (SYNCED, 3) => out.push(Decoded::Synced {
                    seq: u16::from_le_bytes([p[0], p[1]]) as u32,
                    err: (p[2] != 0).then(|| format!("el PC no ha recogido lo enviado: err {}{}", err_name(p[2]), err_hint(p[2]))),
                }),
                (STATS, 17) if (p[0] as usize) < 3 => {
                    let v = |i: usize| u32::from_le_bytes([p[1 + i * 4], p[2 + i * 4], p[3 + i * 4], p[4 + i * 4]]);
                    self.stats[p[0] as usize] = Some([v(0), v(1), v(2), v(3)]);
                    if self.stats.iter().all(Option::is_some) {
                        out.push(Decoded::Reply(stats_text(&self.stats.map(Option::unwrap))));
                        self.stats = Default::default();
                    }
                }
                (ERR, 2) if p[0] == GET_STATS && p[1] == 3 => out.push(Decoded::Err(STATS_OLD_FW.into())),
                (ERR, 2) if p[0] == SET_LED && p[1] == 3 => out.push(Decoded::Err(crate::led::UNSUPPORTED.into())),
                (ERR, 2) if p[0] == SET_NAME && p[1] == 3 => out.push(Decoded::Err(crate::name::UNSUPPORTED.into())),
                (ERR, 2) => out.push(Decoded::Err(format!("el dongle notificó err {} (op 0x{:02x}){}", err_name(p[1]), p[0], err_hint(p[1])))),
                _ => {}
            }
        }
        out
    }

    fn ping(&mut self, seq: u32) -> Option<Vec<u8>> {
        Some(record(PING, &(seq as u16).to_le_bytes()))
    }

    fn sync(&mut self, seq: u32) -> Option<Vec<u8>> {
        Some(record(SYNC, &(seq as u16).to_le_bytes()))
    }

    fn info_has_sync(&self, b: &[u8]) -> bool {
        b.len() >= 6 && u16::from_le_bytes([b[4], b[5]]) & CAP_SYNC != 0
    }

    fn reports(&self, r: &[u8]) -> usize {
        match r.first() {
            Some(&(KEY_DOWN | KEY_UP | BUTTONS_REL | BUTTONS_ABS)) => 1,
            Some(&RELEASE_ALL) => 3,
            _ => 0,
        }
    }

    fn concat_ok(&self) -> bool {
        true
    }

    fn merge(&self, prev: &[u8], next: &[u8]) -> Option<Vec<u8>> {
        merge_records(prev, next)
    }

    fn info_text(&self, bytes: &[u8]) -> String {
        info_text(bytes)
    }

    fn info_name(&self, bytes: &[u8]) -> Option<String> {
        crate::name::from_info_bytes(bytes)
    }

    fn info_sec(&self, bytes: &[u8]) -> Option<(crate::sec::Id, u8)> {
        crate::sec::info_sec(bytes)
    }

    fn check_info(&self, bytes: &[u8]) -> Result<()> {
        match bytes.first() {
            Some(&PROTO_VERSION) | Some(&PROTO_SEC) => Ok(()),
            Some(v) => Err(Error::Transport(format!("el dongle habla el protocolo BLE v{v}; este cliente solo entiende v{PROTO_VERSION} y v{PROTO_SEC}: actualiza el cliente o el firmware"))),
            None => Err(Error::Transport("INFO vacío".into())),
        }
    }
}

/// Dongle BLE v1 simulado (para pruebas y `--port ble-mock`).
pub mod sim;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_por_ble_y_firmware_anterior() {
        let sim = sim::Sim::new();
        let mut c = BleV1::new();
        for l in ["kd 4", "ku 4", "ma 100 200", "mm 1 1"] {
            for f in enc(&mut c, l) {
                sim.handle(&f);
            }
        }
        let f = enc(&mut c, "stats");
        assert_eq!(f, vec![vec![GET_STATS, 0]]);
        let mut out = Vec::new();
        for e in sim.handle(&f[0]) {
            out.extend(c.decode(&e));
        }
        match out.as_slice() {
            [Decoded::Reply(r)] => assert_eq!(r, "kbd_n=2 kbd_fail=0 rel_n=1 rel_fail=0 abs_n=1 abs_fail=0 busy_drop=0 boot_drop=0 ble_rec=5 ble_drop=0 ble_bad=0 ble_conn=1"),
            o => panic!("{o:?}"),
        }
        assert_eq!(enc(&mut c, "stats reset"), vec![vec![GET_STATS, 1, 1]]);
        // un firmware anterior responde UNKNOWN_OP: mensaje claro
        let old = c.decode(&record(ERR, &[GET_STATS, 3]));
        assert!(matches!(old.as_slice(), [Decoded::Err(m)] if m.contains("anterior a GET_STATS")), "{old:?}");
        assert!(info_text(&sim.info_bytes()).ends_with("confirma,stats led=auto name=RiotKVM"), "{}", info_text(&sim.info_bytes()));
    }

    fn enc(c: &mut BleV1, l: &str) -> Vec<Vec<u8>> {
        match c.encode(l).unwrap().action {
            Action::Frames(f) => f,
            Action::ReadInfo => panic!("info"),
        }
    }

    #[test]
    fn keyboard_and_buttons() {
        let mut c = BleV1::new();
        assert_eq!(enc(&mut c, "kd 0x04"), vec![vec![0x01, 1, 0x04]]);
        assert_eq!(enc(&mut c, "ku 0xE0"), vec![vec![0x02, 1, 0xE0]]);
        assert_eq!(enc(&mut c, "kall"), vec![vec![0x03, 0]]);
        assert_eq!(enc(&mut c, "mbr 5"), vec![vec![0x06, 1, 5]]);
        assert_eq!(enc(&mut c, "mba 1"), vec![vec![0x07, 1, 1]]);
        assert!(c.encode("kd 0").is_err());
        assert!(c.encode("kd 0xA5").is_err());
    }

    #[test]
    fn mouse_records() {
        let mut c = BleV1::new();
        assert_eq!(enc(&mut c, "mm -5 3 0"), vec![vec![0x04, 2, (-5i8) as u8, 3]]);
        assert_eq!(enc(&mut c, "mm 1 2 -1"), vec![vec![0x04, 4, 1, 2, 0xFF, 0]]);
        assert_eq!(enc(&mut c, "ma 32767 0 0"), vec![vec![0x05, 4, 0xFF, 0x7F, 0, 0]]);
        assert_eq!(enc(&mut c, "ma 16384 256 3"), vec![vec![0x05, 6, 0x00, 0x40, 0x00, 0x01, 3, 0]]);
        // se recorta como el firmware
        assert_eq!(enc(&mut c, "ma 99999 -4 0"), vec![vec![0x05, 4, 0xFF, 0x7F, 0, 0]]);
        assert_eq!(enc(&mut c, "mm 500 -500 0"), vec![vec![0x04, 2, 127, (-127i8) as u8]]);
    }

    #[test]
    fn requests_and_unsupported() {
        let mut c = BleV1::new();
        let s = c.encode("status").unwrap();
        assert!(s.reply && matches!(s.action, Action::Frames(ref f) if f == &vec![vec![0x11, 0]]));
        assert!(matches!(c.encode("info").unwrap().action, Action::ReadInfo));
        assert!(matches!(c.encode("bootloader"), Err(Error::Usage(_))));
        assert_eq!(enc(&mut c, "mode C"), vec![vec![0x12, 1, 2]]);
        assert_eq!(c.ping(0x1_0003), Some(vec![0x10, 2, 3, 0]));
    }

    #[test]
    fn led_records_info_and_old_firmware() {
        let mut c = BleV1::new();
        assert_eq!(enc(&mut c, "led auto"), vec![vec![SET_LED, 5, 0, 0, 0, 0, 0]]);
        assert_eq!(enc(&mut c, "led off"), vec![vec![SET_LED, 5, 2, 0, 0, 0, 0]]);
        assert_eq!(enc(&mut c, "led FF8800 60"), vec![vec![SET_LED, 5, 1, 0xFF, 0x88, 0, 60]]);
        assert!(c.encode("led ff8800 101").is_err());
        assert!(c.encode("led rojo").is_err());
        // INFO de 13 bytes: caps bit6 y led=
        assert_eq!(info_text(&[1, 1, 2, 2, 0x7f, 0, 0, 0, 1, 0xFF, 0, 0, 50]), "proto=1 fw=1.2.0 mode=C caps=teclado,raton-rel,raton-abs,msc/sd,set-mode,ping,luz led=FF0000@50");
        // simulador: aplica, valida rangos y, como firmware viejo, responde UNKNOWN_OP -> mensaje claro
        let sim = sim::Sim::new();
        assert!(sim.handle(&enc(&mut c, "led 010203 4").concat()).is_empty());
        assert_eq!(sim.state().led, Some([1, 1, 2, 3, 4]));
        assert_eq!(sim.handle(&record(SET_LED, &[3, 0, 0, 0, 0])), vec![record(ERR, &[SET_LED, 2])]);
        assert_eq!(sim.handle(&record(SET_LED, &[1, 0, 0, 0, 101])), vec![record(ERR, &[SET_LED, 2])]);
        assert_eq!(sim.handle(&record(SET_LED, &[1, 0, 0])), vec![record(ERR, &[SET_LED, 4])]);
        sim.0.lock().unwrap().led = None;
        let r = sim.handle(&enc(&mut c, "led off").concat());
        assert_eq!(r, vec![record(ERR, &[SET_LED, 3])]);
        assert_eq!(c.decode(&r[0]), vec![Decoded::Err(crate::led::UNSUPPORTED.into())]);
    }

    #[test]
    fn name_records_info_and_old_firmware() {
        let mut c = BleV1::new();
        assert_eq!(enc(&mut c, "name Rack-3"), vec![[vec![SET_NAME, 7, 6], b"Rack-3".to_vec()].concat()]);
        assert!(c.encode("name con espacio").is_err());
        assert!(c.encode("name 123456789012345678901").is_err());
        assert!(c.encode("name").is_err());
        // INFO de 1.3.0: caps bit7 y name=
        let sim = sim::Sim::new();
        assert_eq!(info_text(&sim.info_bytes()), "proto=1 fw=1.4.0 mode=C caps=teclado,raton-rel,raton-abs,msc/sd,set-mode,ping,luz,nombre,confirma,stats led=auto name=RiotKVM");
        assert_eq!(c.info_name(&sim.info_bytes()), Some("RiotKVM".into()));
        // simulador: aplica, valida y len 0 vuelve a RiotKVM
        assert!(sim.handle(&enc(&mut c, "name Rack3").concat()).is_empty());
        assert_eq!(sim.state().name.as_deref(), Some("Rack3"));
        assert_eq!(crate::name::from_info_bytes(&sim.info_bytes()), Some("Rack3".into()));
        assert_eq!(sim.handle(&record(SET_NAME, &[2, b' ', b'a'])), vec![record(ERR, &[SET_NAME, 2])]);
        assert_eq!(sim.handle(&record(SET_NAME, &[5, b'a'])), vec![record(ERR, &[SET_NAME, 4])]);
        assert!(sim.handle(&record(SET_NAME, &[0])).is_empty());
        assert_eq!(sim.state().name.as_deref(), Some("RiotKVM"));
        // firmware 1.2.0: UNKNOWN_OP -> mensaje claro; INFO sin nombre
        sim.0.lock().unwrap().name = None;
        assert_eq!(crate::name::from_info_bytes(&sim.info_bytes()), None);
        let r = sim.handle(&enc(&mut c, "name X").concat());
        assert_eq!(r, vec![record(ERR, &[SET_NAME, 3])]);
        assert_eq!(c.decode(&r[0]), vec![Decoded::Err(crate::name::UNSUPPORTED.into())]);
    }

    #[test]
    fn type_expands_with_us_layout() {
        let mut c = BleV1::new();
        let f = enc(&mut c, "type Ab");
        // 'A' = shift+a: kd shift, kd a, ku a, ku shift; 'b' = kd b, ku b
        let flat: Vec<(u8, u8)> = f.iter().map(|r| (r[0], r[2])).collect();
        assert_eq!(flat, vec![(1, 0xE1), (1, 0x04), (2, 0x04), (2, 0xE1), (1, 0x05), (2, 0x05)]);
    }

    #[test]
    fn decode_state_pong_err() {
        let mut c = BleV1::new();
        // STATE: host+suspend no, sd, hid, sd avail; leds caps; mode C
        let evt = [record(STATE, &[0b0011_0101, 0x02, 2]), record(PONG, &[7, 0, 0x10, 0x27, 0, 0]), record(ERR, &[0x01, 5])].concat();
        let d = c.decode(&evt);
        assert_eq!(d[0], Decoded::Reply("host=1 leds=0x02 hidready=1 susp=0 proto=report sd=1 mode=C".into()));
        assert_eq!(d[1], Decoded::Status("host=1 leds=0x02 hidready=1 susp=0 proto=report sd=1 mode=C".into()));
        assert_eq!(d[2], Decoded::Pong { seq: 7 });
        assert!(matches!(&d[3], Decoded::Err(m) if m.contains("nohost") && m.contains("0x01")), "{:?}", d[3]);
        // el texto de STATE lo entiende parse_status
        let m = crate::protocol::parse_status("host=1 leds=0x02 hidready=1 susp=0 proto=boot sd=1 mode=C").unwrap();
        assert_eq!(m["leds"], 2);
        assert_eq!(m["proto"], "boot");
    }

    #[test]
    fn info_text_and_split() {
        assert_eq!(info_text(&[1, 0, 3, 2, 0b100111, 0, 0, 0]), "proto=1 fw=0.3.0 mode=C caps=teclado,raton-rel,raton-abs,ping");
        assert_eq!(info_text(&[1, 1, 0, 2, 0b111111, 0, 7, 0]), "proto=1 fw=1.0.7 mode=C caps=teclado,raton-rel,raton-abs,msc/sd,set-mode,ping");
        // 6 bytes (sin [6..7]) sigue siendo legible: patch 0
        assert_eq!(info_text(&[1, 1, 2, 0, 1, 0]), "proto=1 fw=1.2.0 mode=A caps=teclado");
        let buf = [record(KEY_DOWN, &[4]), record(RELEASE_ALL, &[])].concat();
        let (r, trunc) = split_records(&buf);
        assert_eq!(r.len(), 2);
        assert!(!trunc);
        let (r, trunc) = split_records(&[0x01, 5, 1]); // len excede
        assert!(r.is_empty() && trunc);
    }

    #[test]
    fn merge_motion() {
        let a = record(MOUSE_REL, &[10, 5]);
        let b = record(MOUSE_REL, &[20, (-3i8) as u8]);
        assert_eq!(merge_records(&a, &b), Some(record(MOUSE_REL, &[30, 2])));
        assert!(merge_records(&record(MOUSE_REL, &[100, 0]), &record(MOUSE_REL, &[100, 0])).is_none(), "se pasa de 127");
        let (x, y) = (record(MOUSE_ABS, &[1, 0, 2, 0]), record(MOUSE_ABS, &[9, 0, 8, 0]));
        assert_eq!(merge_records(&x, &y), Some(y.clone()));
        assert!(merge_records(&a, &y).is_none());
        assert!(merge_records(&record(KEY_DOWN, &[4]), &record(KEY_DOWN, &[4])).is_none());
    }

    #[test]
    fn sim_dongle_follows_the_spec() {
        let sim = sim::Sim::new();
        let mut c = BleV1::new();
        let w = [enc(&mut c, "kd 4"), enc(&mut c, "kd 0xE0"), enc(&mut c, "mm 3 4 0"), enc(&mut c, "mba 1")].concat().concat();
        assert!(sim.handle(&w).is_empty());
        let s = sim.state();
        assert!(s.keys.contains(&4) && s.keys.contains(&0xE0));
        assert_eq!(s.rel_total, (3, 4));
        assert_eq!(s.buttons_abs, 1);
        let r = sim.handle(&enc(&mut c, "kall").concat());
        assert!(r.is_empty());
        assert!(sim.state().keys.is_empty() && sim.state().buttons_abs == 0);
        // sin host: ERR NO_HOST
        sim.set_flags(0b0001_0000);
        let r = sim.handle(&enc(&mut c, "kd 4").concat());
        assert_eq!(r, vec![record(ERR, &[KEY_DOWN, 5])]);
        // modo sin HID
        sim.set_flags(0);
        assert_eq!(sim.handle(&enc(&mut c, "kd 4").concat()), vec![record(ERR, &[KEY_DOWN, 6])]);
        // ping
        let r = sim.handle(&c.ping(9).unwrap());
        let d = c.decode(&r[0]);
        assert_eq!(d, vec![Decoded::Pong { seq: 9 }]);
        // registro desconocido se salta con UNKNOWN_OP; truncado -> MALFORMED
        let r = sim.handle(&[0x55, 1, 0, 0x11, 0]);
        assert_eq!(r[0][..4], [ERR, 2, 0x55, 3]);
        let r = sim.handle(&[0x01, 9, 1]);
        assert_eq!(r[0], record(ERR, &[0, 4]));
    }

    #[test]
    fn incompatible_protocol_version_is_refused_and_info_reads() {
        use crate::transport::ble::{mockble::MockDongle, BleOptions, BleTransport};
        use crate::transport::{LinkState, Transport};
        let d = MockDongle::new();
        d.set_info(&[3, 0, 1, 2, 0, 0, 0, 0]);
        let t = BleTransport::spawn(d.connector(), Box::new(BleV1::new()), BleOptions::default());
        // espera por condición (hasta 20 s), no un sleep fijo
        let t0 = std::time::Instant::now();
        loop {
            match t.link_state() {
                Some(LinkState::Reconnecting { reason, .. }) if reason.contains("v3") => break,
                other => assert!(t0.elapsed() < std::time::Duration::from_secs(20), "debía rechazar el dongle: {other:?}"),
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        drop(t);
        // y con v1 la orden `info` devuelve la lectura de INFO ya formateada
        let d = MockDongle::new();
        let mut t = BleTransport::open(d.connector(), Box::new(BleV1::new()), BleOptions::default(), std::time::Duration::from_secs(20)).unwrap();
        let r = t.send("info", true).unwrap().unwrap();
        assert!(r.starts_with("proto=1 fw=0.1.0 mode=C caps=teclado,raton-rel,raton-abs"), "{r}");
        assert_eq!(crate::FwVersion::from_info_reply(&r), Some(crate::FwVersion::new(0, 1, 0)));
    }

    // ---------- propietarios y cifrado (BLE proto 2) en el simulador ----------

    use crate::sec;

    fn drive(sim: &sim::Sim, conn: u32, cid: sec::Id, key: Option<sec::Key>, pair: Option<&str>) -> crate::Result<sec::Authed> {
        sim.authenticate(conn, cid, key, pair)
    }

    /// Cliente autenticado: cifra órdenes y descifra lo que contesta el dongle.
    fn send_enc(sim: &sim::Sim, conn: u32, a: &mut sec::Authed, plain: &[u8]) -> Vec<Decoded> {
        let mut c = BleV1::new();
        sim.handle_on(conn, &a.tx.seal(plain)).iter().flat_map(|e| c.decode(&a.rx.open(e).expect("EVT cifrado válido"))).collect()
    }

    #[test]
    fn sim_empareja_autentica_y_cifra() {
        let sim = sim::Sim::secure();
        assert!(sim.adv().unwrap().pairing(), "sin propietarios: emparejamiento automático");
        assert!(info_text(&sim.info_bytes()).starts_with("proto=2 fw=1.5.0"), "{}", info_text(&sim.info_bytes()));
        assert!(info_text(&sim.info_bytes()).ends_with("owners=0 pairing=1"), "{}", info_text(&sim.info_bytes()));
        let (cid, conn) = ([1u8; 8], sim.connect());
        let mut a = drive(&sim, conn, cid, None, Some("portátil")).unwrap();
        let k = a.paired.expect("clave nueva");
        assert_eq!(sim.state().sec.unwrap().owners, vec![(cid, k, "portátil".to_string())], "el dongle guarda la misma K");
        assert!(!sim.adv().unwrap().pairing() && sim.adv().unwrap().in_use() && sim.adv().unwrap().has_owners());
        // órdenes cifradas: llegan al HID
        assert!(send_enc(&sim, conn, &mut a, &[record(KEY_DOWN, &[4]), record(PING, &[5, 0])].concat()).contains(&Decoded::Pong { seq: 5 }));
        assert!(sim.state().keys.contains(&4));
        // propietarios
        let mut c = BleV1::new();
        let Action::Frames(f) = c.encode("owners").unwrap().action else { panic!() };
        let evts: Vec<Vec<u8>> = sim.handle_on(conn, &a.tx.seal(&f[0])).iter().map(|e| a.rx.open(e).unwrap()).collect();
        let d: Vec<Decoded> = evts.iter().flat_map(|e| c.decode(e)).collect();
        assert_eq!(d, vec![Decoded::Reply(format!("slot=0 id={} name=portátil", sec::hex(&cid)))]);
    }

    #[test]
    fn sim_rechaza_no_propietarios_y_descarta_lo_no_autenticado() {
        let sim = sim::Sim::secure();
        sim.add_owner([1; 8], [7; 32], "A");
        // un no propietario: NOT_OWNER
        let e = drive(&sim, sim.connect(), [2; 8], Some([9; 32]), None).err().unwrap();
        assert!(e.message().starts_with("[no-propietario]"), "{e}");
        // PAIR fuera de emparejamiento: NOT_PAIRING
        let e = drive(&sim, sim.connect(), [2; 8], None, Some("B")).err().unwrap();
        assert!(e.message().starts_with("[no-emparejando]"), "{e}");
        // la clave equivocada: AUTH
        let e = drive(&sim, sim.connect(), [1; 8], Some([8; 32]), None).err().unwrap();
        assert!(e.message().starts_with("[autenticación]"), "{e}");
        // órdenes sin autenticar: ERR AUTH + NEED_AUTH y no llegan al HID
        let conn = sim.connect();
        let r = sim.handle_on(conn, &[record(KEY_DOWN, &[4]), record(MOUSE_REL, &[5, 5])].concat());
        assert_eq!(r, vec![[record(ERR, &[KEY_DOWN, sec::ERR_AUTH]), record(sec::NEED_AUTH, &[]), record(ERR, &[MOUSE_REL, sec::ERR_AUTH]), record(sec::NEED_AUTH, &[])].concat()]);
        assert!(sim.state().keys.is_empty() && sim.state().rel_total == (0, 0));
        assert_eq!(sim.state().sec.unwrap().refused, 2);
        assert!(BleV1::new().decode(&r[0]).iter().any(|d| matches!(d, Decoded::Err(m) if m.contains("auth"))));
    }

    #[test]
    fn sim_desplaza_corta_bloques_malos_libera_y_se_llena() {
        let sim = sim::Sim::secure();
        let c1 = sim.connect();
        let mut a1 = drive(&sim, c1, [1; 8], None, Some("A")).unwrap();
        // otro equipo con BOOT 2,5 s
        sim.open_pairing();
        let c2 = sim.connect();
        let a2 = drive(&sim, c2, [2; 8], None, Some("B")).unwrap();
        assert!(a2.displaced, "B desplaza a A (solo una autenticada)");
        assert_eq!(sim.take_cut(c1).as_deref(), Some("desplazado por otro propietario"));
        assert!(sim.handle_on(c1, &a1.tx.seal(&record(KEY_DOWN, &[4]))).is_empty() && sim.state().keys.is_empty());
        // un bloque que no descifra corta la conexión
        let mut a2 = a2;
        let mut bad = a2.tx.seal(&record(KEY_DOWN, &[5]));
        bad[0] ^= 0x55;
        assert!(sim.handle_on(c2, &bad).is_empty());
        assert_eq!(sim.take_cut(c2).as_deref(), Some("bloque cifrado inválido"));
        assert!(!sim.state().keys.contains(&5) && !sim.adv().unwrap().in_use());
        // A vuelve (reconecta y se autentica de nuevo) y quita a B; luego «Liberar este dongle»
        let c3 = sim.connect();
        let mut a3 = drive(&sim, c3, [1; 8], a1.paired, None).unwrap();
        assert!(!a3.displaced);
        send_enc(&sim, c3, &mut a3, &record(sec::FORGET, &[0xFF]));
        assert!(sim.take_cut(c3).unwrap().starts_with("liberado"));
        assert_eq!(sim.state().sec.unwrap().owners.len(), 1, "queda B");
        // llenar: 4 propietarios; un 5.º -> FULL
        for i in 3..6u8 {
            sim.open_pairing();
            drive(&sim, sim.connect(), [i; 8], None, Some("x")).unwrap();
        }
        sim.open_pairing();
        let e = drive(&sim, sim.connect(), [9; 8], None, Some("y")).err().unwrap();
        assert!(e.message().starts_with("[lleno]"), "{e}");
        // quitar a otro por su hueco
        let c = sim.connect();
        let mut a = drive(&sim, c, [5; 8], None, Some("x")).unwrap(); // re-emparejar sustituye su clave
        send_enc(&sim, c, &mut a, &record(sec::FORGET, &[0]));
        assert_eq!(sim.state().sec.unwrap().owners.len(), 3);
        let _ = &mut a1;
    }
}
