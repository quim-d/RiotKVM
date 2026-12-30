//! Idioma de la GUI: català, castellano o English, en caliente.
//!
//! `t("clave")` devuelve el texto en el idioma actual; `tf!("clave", a, b)` sustituye `{0}`, `{1}`... de la
//! plantilla traducida (cada idioma puede ordenarlos a su manera). El idioma vive en un atómico global y se guarda en
//! `lang.txt` (directorio de estado de `riotkvm_core::config`). Sin fichero: el del sistema si es ca/es/en; si no, es.
//!
//! Los textos están en `assets/texts.csv` (clave, contexto y los tres idiomas), incrustado en el binario. Para
//! probar cambios sin recompilar: `riotkvm-gui --export-texts /tmp/texts.csv` y luego
//! `RIOTKVM_GUI_TEXTS=/tmp/texts.csv riotkvm-gui`, que recarga el fichero cada vez que se guarda.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const FILE: &str = "lang.txt";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Ca = 0,
    Es = 1,
    En = 2,
}

impl Lang {
    pub const ALL: [Lang; 3] = [Lang::Ca, Lang::Es, Lang::En];

    pub fn code(self) -> &'static str {
        match self {
            Lang::Ca => "ca",
            Lang::Es => "es",
            Lang::En => "en",
        }
    }

    /// Nombre del idioma en ese mismo idioma (botones del selector).
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::Ca => "Català",
            Lang::Es => "Castellano",
            Lang::En => "English",
        }
    }

    /// `ca`, `es-ES`, `en_US.UTF-8`, `ca-ES@valencia`... -> idioma, si es uno de los tres.
    pub fn from_tag(tag: &str) -> Option<Lang> {
        let base = tag.trim().split(['-', '_', '.', '@']).next().unwrap_or("").to_ascii_lowercase();
        match base.as_str() {
            "ca" => Some(Lang::Ca),
            "es" => Some(Lang::Es),
            "en" => Some(Lang::En),
            _ => None,
        }
    }
}

static CUR: AtomicU8 = AtomicU8::new(Lang::Es as u8);

/// Al arrancar: lo guardado > el idioma del sistema (si es ca/es/en) > castellano.
pub fn init() {
    let l = riotkvm_core::config::load(FILE).and_then(|t| Lang::from_tag(&t)).or_else(system).unwrap_or(Lang::Es);
    CUR.store(l as u8, Relaxed);
    dev_init();
}

/// Primer idioma preferido del sistema que sea uno de los tres (macOS: AppleLanguages; Unix: LC_ALL/LANG...).
fn system() -> Option<Lang> {
    sys_locale::get_locales().find_map(|l| Lang::from_tag(&l))
}

pub fn lang() -> Lang {
    match CUR.load(Relaxed) {
        0 => Lang::Ca,
        2 => Lang::En,
        _ => Lang::Es,
    }
}

/// Cambia el idioma (en caliente) y lo guarda.
pub fn set(l: Lang) {
    CUR.store(l as u8, Relaxed);
    riotkvm_core::config::save(FILE, l.code());
}


// ---- tabla de textos: assets/texts.csv
//
// Todos los textos visibles de la GUI viven en `assets/texts.csv` (columnas `clave,contexto,ca,es,en`), que se
// incrusta en el binario y se lee una vez al primer uso (~400 filas: microsegundos). Para probar textos sin
// recompilar, `RIOTKVM_GUI_TEXTS=/ruta/texts.csv` superpone ese fichero y lo recarga en caliente al guardarlo (ver
// `poll`); `riotkvm-gui --export-texts FICHERO` escribe el incrustado para empezar a editar.

/// El CSV de textos tal cual va en el binario. Si está mal formado lo detectan los tests (`embedded_csv_is_valid`).
pub const EMBEDDED_CSV: &str = include_str!("../assets/texts.csv");

/// Cabecera obligatoria del CSV. Las columnas de idioma van en el orden de [`Lang::ALL`].
const HEADER: [&str; 5] = ["clave", "contexto", "ca", "es", "en"];

/// Una fila del CSV de textos.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: String,
    pub context: String,
    /// [català, castellano, English]
    pub text: [String; 3],
    /// línea del fichero donde empieza la fila (para los mensajes de error)
    pub line: usize,
}

type Table = HashMap<&'static str, [&'static str; 3]>;

/// Registros de un CSV (RFC 4180): coma como separador; comillas dobles para los campos con comas, comillas
/// (escritas `""`) o saltos de línea; `\n` o `\r\n`. Además: se ignoran las líneas en blanco, el BOM inicial y las
/// líneas de comentario (las que empiezan por `#`). Devuelve `(línea, campos)`.
fn records(src: &str) -> Result<Vec<(usize, Vec<String>)>, String> {
    let mut out = Vec::new();
    let mut chars = src.strip_prefix('\u{feff}').unwrap_or(src).chars().peekable();
    let mut line = 1;
    while chars.peek().is_some() {
        let start = line;
        if chars.peek() == Some(&'#') {
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
            }
            line += 1;
            continue;
        }
        let mut fields = Vec::new();
        let mut field = String::new();
        loop {
            if chars.peek() == Some(&'"') && field.is_empty() {
                chars.next();
                loop {
                    match chars.next() {
                        None => return Err(format!("línea {start}: comillas sin cerrar")),
                        Some('"') if chars.peek() == Some(&'"') => {
                            chars.next();
                            field.push('"');
                        }
                        Some('"') => break,
                        Some(c) => {
                            line += (c == '\n') as usize;
                            field.push(c);
                        }
                    }
                }
                match chars.peek() {
                    None | Some(',') | Some('\n') | Some('\r') => {}
                    Some(_) => return Err(format!("línea {line}: texto después de cerrar las comillas")),
                }
            }
            match chars.next() {
                Some(',') => fields.push(std::mem::take(&mut field)),
                Some('\r') if chars.peek() == Some(&'\n') => {}
                None | Some('\n') => {
                    fields.push(std::mem::take(&mut field));
                    line += 1;
                    break;
                }
                Some(c) => field.push(c),
            }
        }
        if !(fields.len() == 1 && fields[0].trim().is_empty()) && !fields[0].starts_with('#') {
            out.push((start, fields));
        }
    }
    Ok(out)
}

/// Lee un CSV de textos: cabecera `clave,contexto,ca,es,en` y una fila por clave, sin claves repetidas. Las
/// columnas vacías de más al final (las que añaden algunas hojas de cálculo) se toleran. No exige que estén los tres
/// idiomas: en un fichero de pruebas una celda vacía deja el texto incrustado.
pub fn parse(src: &str) -> Result<Vec<Row>, String> {
    let mut recs = records(src)?.into_iter();
    let Some((hl, header)) = recs.next() else { return Err("fichero vacío: falta la cabecera".into()) };
    let header: Vec<&str> = header.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if header != HEADER {
        return Err(format!("línea {hl}: la cabecera debe ser «{}»", HEADER.join(",")));
    }
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for (line, mut f) in recs {
        while f.len() > HEADER.len() && f.last().is_some_and(|s| s.trim().is_empty()) {
            f.pop();
        }
        if f.len() != HEADER.len() {
            return Err(format!("línea {line}: {} columnas (deben ser {})", f.len(), HEADER.len()));
        }
        let mut f = f.into_iter();
        let mut next = || f.next().unwrap_or_default();
        let (key, context) = (next().trim().to_string(), next());
        let text = [next(), next(), next()];
        if key.is_empty() {
            return Err(format!("línea {line}: falta la clave"));
        }
        if !seen.insert(key.clone()) {
            return Err(format!("línea {line}: clave repetida «{key}»"));
        }
        rows.push(Row { key, context, text, line });
    }
    Ok(rows)
}

/// Los textos viven toda la ejecución: el incrustado se lee una vez y cada recarga de pruebas deja la anterior en
/// memoria (unos KB por recarga, solo con `RIOTKVM_GUI_TEXTS`), así `t()` puede seguir devolviendo `&'static str`.
fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn embedded() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| match parse(EMBEDDED_CSV) {
        Ok(rows) => rows.into_iter().map(|r| (leak(r.key), r.text.map(leak))).collect(),
        Err(e) => {
            // imposible si pasan los tests; sin tabla se ven las claves, pero la app sigue
            eprintln!("riotkvm-gui: assets/texts.csv incrustado no válido: {e}");
            HashMap::new()
        }
    })
}

/// Textos de `RIOTKVM_GUI_TEXTS` (nulo si no hay): se sustituye entero en cada recarga.
static OVERLAY: AtomicPtr<Table> = AtomicPtr::new(std::ptr::null_mut());

fn overlay() -> Option<&'static Table> {
    // SAFETY: solo se guardan punteros de `Box::leak`, que no se liberan nunca
    unsafe { OVERLAY.load(Acquire).as_ref() }
}

/// Texto de `key` en el idioma actual (la propia clave si no existe: el test lo impide).
pub fn t(key: &'static str) -> &'static str {
    t_or(key)
}

/// Como `t`, pero para textos que pueden no tener traducción (nombres de teclas): si no hay entrada, el propio texto.
pub fn t_or(key: &'static str) -> &'static str {
    let l = lang() as usize;
    overlay().and_then(|o| o.get(key)).or_else(|| embedded().get(key)).map(|v| v[l]).unwrap_or(key)
}

// ---- modo de pruebas: RIOTKVM_GUI_TEXTS

struct Dev {
    path: std::path::PathBuf,
    state: Mutex<DevState>,
}

struct DevState {
    checked: Instant,
    mtime: Option<SystemTime>,
    /// resultado de la carga inicial, para la barra de estado (solo si falló)
    pending: Option<String>,
}

static DEV: OnceLock<Option<Dev>> = OnceLock::new();

/// Lee el CSV de pruebas y lo superpone. Las celdas vacías y las claves que falten quedan con el texto incrustado.
/// Devuelve cuántas claves trae.
fn load_overlay(path: &std::path::Path) -> Result<usize, String> {
    let src = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let rows = parse(&src)?;
    let base = embedded();
    let mut table = Table::new();
    let mut unknown = Vec::new();
    for r in rows {
        let Some(&orig) = base.get(r.key.as_str()) else {
            unknown.push(r.key);
            continue;
        };
        let mut v = orig;
        for (i, s) in r.text.into_iter().enumerate() {
            if !s.trim().is_empty() {
                v[i] = leak(s);
            }
        }
        table.insert(leak(r.key), v);
    }
    if !unknown.is_empty() {
        eprintln!("riotkvm-gui: {}: claves que la app no usa (¿erratas?): {}", path.display(), unknown.join(", "));
    }
    let n = table.len();
    OVERLAY.store(Box::into_raw(Box::new(table)), Release);
    Ok(n)
}

fn dev_init() {
    DEV.get_or_init(|| {
        let path = std::path::PathBuf::from(riotkvm_core::config::env_os("GUI_TEXTS")?);
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let pending = match load_overlay(&path) {
            Ok(n) => {
                eprintln!("riotkvm-gui: textos de {} ({n} claves); se recargan al guardar", path.display());
                None
            }
            Err(e) => {
                let msg = crate::tf!("dev.texts_error", path.display(), e);
                eprintln!("riotkvm-gui: {msg}");
                Some(msg)
            }
        };
        Some(Dev { path, state: Mutex::new(DevState { checked: Instant::now(), mtime, pending }) })
    });
}

/// Con `RIOTKVM_GUI_TEXTS`: llamar en cada repintado (la GUI repinta al menos cada segundo). Como mucho una vez por
/// segundo mira la fecha de modificación del fichero y, si ha cambiado, lo recarga. Devuelve el aviso para la barra
/// de estado: `Ok` recargado, `Err` fichero no válido (se quedan los textos anteriores). Sin la variable, `None` y
/// nada más.
pub fn poll() -> Option<Result<String, String>> {
    let dev = DEV.get()?.as_ref()?;
    let mut st = dev.state.lock().ok()?;
    if let Some(e) = st.pending.take() {
        return Some(Err(e));
    }
    if st.checked.elapsed() < Duration::from_secs(1) {
        return None;
    }
    st.checked = Instant::now();
    let mtime = std::fs::metadata(&dev.path).and_then(|m| m.modified()).ok();
    if mtime == st.mtime {
        return None;
    }
    st.mtime = mtime;
    Some(match load_overlay(&dev.path) {
        Ok(n) => Ok(crate::tf!("dev.texts_reloaded", dev.path.display(), n)),
        Err(e) => {
            let msg = crate::tf!("dev.texts_error", dev.path.display(), e);
            eprintln!("riotkvm-gui: {msg}");
            Err(msg)
        }
    })
}

/// `--export-texts FICHERO` (`-` = salida estándar): el CSV incrustado, comentarios incluidos.
pub fn export(path: &std::path::Path) -> std::io::Result<()> {
    if path.as_os_str() == "-" {
        use std::io::Write;
        std::io::stdout().write_all(EMBEDDED_CSV.as_bytes())
    } else {
        std::fs::write(path, EMBEDDED_CSV)
    }
}

/// Sustituye `{0}`, `{1}`... en `tpl`. Lo que no sea `{número}` se copia tal cual.
pub fn fill(tpl: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(tpl.len() + 16);
    let mut rest = tpl;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('}').map(|j| (j, after[..j].parse::<usize>())) {
            Some((j, Ok(n))) if n < args.len() => {
                out.push_str(&args[n].to_string());
                rest = &after[j + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `tf!("clave", a, b)`: plantilla traducida con `{0}`, `{1}`... sustituidos.
#[macro_export]
macro_rules! tf {
    ($key:literal $(, $arg:expr)* $(,)?) => {
        $crate::i18n::fill($crate::i18n::t($key), &[$(&$arg as &dyn std::fmt::Display),*])
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Marcadores `{n}` de una plantilla, ordenados.
    fn marks(s: &str) -> Vec<usize> {
        let mut v = Vec::new();
        let mut rest = s;
        while let Some(i) = rest.find('{') {
            rest = &rest[i + 1..];
            if let Some(j) = rest.find('}') {
                if let Ok(n) = rest[..j].parse() {
                    v.push(n);
                }
            }
        }
        v.sort();
        v
    }

    fn rows() -> Vec<Row> {
        parse(EMBEDDED_CSV).unwrap_or_else(|e| panic!("assets/texts.csv: {e}"))
    }

    /// Zona de la interfaz de una clave: su prefijo (`tl.foo` -> `tl`); los nombres de teclas no llevan prefijo.
    fn zone(k: &str) -> &str {
        match k.split_once('.') {
            Some((p, _)) if !k.contains(' ') => p,
            _ => "(teclas)",
        }
    }

    /// El CSV incrustado se lee entero y cada fila trae contexto y los tres idiomas, con los mismos marcadores.
    #[test]
    fn embedded_csv_is_valid() {
        let rows = rows();
        assert!(rows.len() > 400, "solo {} filas en assets/texts.csv", rows.len());
        for r in &rows {
            assert!(!r.key.chars().any(char::is_control), "línea {}: clave con caracteres de control", r.line);
            assert!(!r.context.trim().is_empty(), "línea {}: {}: falta el contexto", r.line, r.key);
            for (i, s) in r.text.iter().enumerate() {
                assert!(!s.trim().is_empty(), "línea {}: {}: falta el texto en {}", r.line, r.key, Lang::ALL[i].code());
                assert_eq!(marks(s), marks(&r.text[1]), "línea {}: {}: marcadores distintos en {}", r.line, r.key, Lang::ALL[i].code());
            }
        }
        assert_eq!(embedded().len(), rows.len());
    }

    /// Las filas van agrupadas por zona de la interfaz: cada prefijo, en un solo bloque.
    #[test]
    fn csv_is_grouped_by_zone() {
        let mut done: Vec<&str> = Vec::new();
        let rows = rows();
        for r in &rows {
            let z = zone(&r.key);
            if done.last() != Some(&z) {
                assert!(!done.contains(&z), "línea {}: {} debería ir con el resto de «{z}.»", r.line, r.key);
                done.push(z);
            }
        }
    }

    /// Topes de longitud por tipo de texto: nombres de botón, pestaña o chip cortos; el resto, una o dos líneas.
    #[test]
    fn texts_stay_short() {
        // datos técnicos o detalle que solo sale al pasar el ratón
        const LONG_OK: &[&str] = &["bar.stats", "tl.sd_intro_d"];
        for r in rows() {
            let k = r.key.as_str();
            for s in r.text.iter() {
                let n = s.chars().count();
                let label = ["top.", "s.tab_", "tl.tab_", "b.", "nav.", "th."].iter().any(|p| k.starts_with(p)) && !k.ends_with("_d") && !k.ends_with("_tip");
                if label {
                    assert!(n <= 24, "{k}: nombre de {n} caracteres (máx. 24): {s}");
                } else if !LONG_OK.contains(&k) {
                    assert!(n <= 112, "{k}: texto de {n} caracteres (máx. 112): {s}");
                }
            }
        }
    }

    #[test]
    fn csv_parser() {
        let src = "\u{feff}# comentario, con \"comillas\"\nclave,contexto,ca,es,en\r\n\n\
                   a.b,\"ctx, con coma\",\"di \"\"hola\"\"\",\"dos\nlíneas\",x\r\n\
                   \"# no es comentario\",c,1,2,3\n\
                   c.d,c,1,,3,,\n";
        let rows = parse(src).unwrap();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].key, "a.b");
        assert_eq!(rows[0].line, 4);
        assert_eq!(rows[0].context, "ctx, con coma");
        assert_eq!(rows[0].text, ["di \"hola\"".to_string(), "dos\nlíneas".into(), "x".into()]);
        assert_eq!(rows[1].key, "c.d");
        assert_eq!(rows[1].line, 7);
        assert_eq!(rows[1].text[1], "");
        let err = |s: &str| parse(s).unwrap_err();
        assert!(err("").contains("cabecera"));
        assert!(err("clave,ca,es,en\n").contains("cabecera"));
        assert!(err("clave,contexto,ca,es,en\na,b,c\n").contains("línea 2: 3 columnas"));
        assert!(err("clave,contexto,ca,es,en\na,\"b,c,d,e\n").contains("comillas sin cerrar"));
        assert!(err("clave,contexto,ca,es,en\na,\"b\"x,c,d,e\n").contains("después de cerrar"));
        assert!(err("clave,contexto,ca,es,en\na,b,c,d,e\na,b,c,d,e\n").contains("línea 3: clave repetida"));
        assert!(err("clave,contexto,ca,es,en\n,b,c,d,e\n").contains("falta la clave"));
    }

    /// Exportar el CSV y volver a leerlo da lo mismo (es el punto de partida del modo de pruebas).
    #[test]
    fn export_roundtrip() {
        let dir = std::env::temp_dir().join(format!("riotkvm-texts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("texts.csv");
        export(&f).unwrap();
        assert_eq!(parse(&std::fs::read_to_string(&f).unwrap()).unwrap(), rows());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Todo el código de la GUI salvo este módulo (`every_source_is_listed` comprueba que no falta ninguno).
    const SOURCES: &[(&str, &str)] = &[
        ("app.rs", include_str!("app.rs")),
        ("app/drawer.rs", include_str!("app/drawer.rs")),
        ("app/input.rs", include_str!("app/input.rs")),
        ("app/prefs.rs", include_str!("app/prefs.rs")),
        ("app/statusbar.rs", include_str!("app/statusbar.rs")),
        ("app/topbar.rs", include_str!("app/topbar.rs")),
        ("app/video_view.rs", include_str!("app/video_view.rs")),
        ("clip.rs", include_str!("clip.rs")),
        ("dlog.rs", include_str!("dlog.rs")),
        ("dongles.rs", include_str!("dongles.rs")),
        ("hook.rs", include_str!("hook.rs")),
        ("hook/mac.rs", include_str!("hook/mac.rs")),
        ("icons.rs", include_str!("icons.rs")),
        ("kit.rs", include_str!("kit.rs")),
        ("main.rs", include_str!("main.rs")),
        ("mcpinst.rs", include_str!("mcpinst.rs")),
        ("settings.rs", include_str!("settings.rs")),
        ("share.rs", include_str!("share.rs")),
        ("term.rs", include_str!("term.rs")),
        ("termpanel.rs", include_str!("termpanel.rs")),
        ("theme.rs", include_str!("theme.rs")),
        ("tools.rs", include_str!("tools.rs")),
        ("updates.rs", include_str!("updates.rs")),
    ];

    /// `SOURCES` recoge todos los `.rs` de `src/`: un módulo nuevo que no se añada dejaría sus claves sin comprobar.
    #[test]
    fn every_source_is_listed() {
        fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, base, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        walk(&src, &src, &mut found);
        for f in found.iter().filter(|f| *f != "i18n.rs") {
            assert!(SOURCES.iter().any(|(n, _)| n == f), "falta src/{f} en i18n::tests::SOURCES");
        }
    }

    /// Toda clave usada con `t("...")` o `tf!("...")` en el código de la GUI existe en el CSV.
    #[test]
    fn every_used_key_exists() {
        let mut n = 0;
        for (_, src) in SOURCES {
            for pat in ["t(\"", "tf!(\""] {
                let mut from = 0;
                while let Some(i) = src[from..].find(pat).map(|i| i + from) {
                    from = i + pat.len();
                    let prev = src[..i].chars().next_back();
                    if prev.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                        continue; // hint_text(", .on_hover_text("... no son llamadas a t()
                    }
                    let key = &src[from..from + src[from..].find('"').unwrap()];
                    assert!(embedded().contains_key(key), "falta la clave {key:?} en assets/texts.csv");
                    n += 1;
                }
            }
        }
        assert!(n > 100, "solo {n} usos de t()/tf!: ¿ha cambiado la sintaxis?");
    }

    /// Y al revés: toda clave del CSV sale en el código (como literal `"clave"`, que cubre también las que se
    /// pasan por tablas o variables antes de llegar a `t()`/`t_or()`). Una clave que nadie usa es texto muerto.
    #[test]
    fn every_key_is_used() {
        let unused: Vec<String> = rows().into_iter().map(|r| r.key).filter(|k| !SOURCES.iter().chain([&("i18n.rs", include_str!("i18n.rs"))]).any(|(_, src)| src.contains(&format!("\"{k}\"")))).collect();
        assert!(unused.is_empty(), "claves sin usar en assets/texts.csv: {unused:?}");
    }

    /// Las claves que usa este módulo (fuera de `SOURCES`) también existen.
    #[test]
    fn dev_keys_exist() {
        for k in ["dev.texts_error", "dev.texts_reloaded"] {
            assert!(embedded().contains_key(k), "falta la clave {k:?} en assets/texts.csv");
        }
    }

    #[test]
    fn fill_and_tags() {
        assert_eq!(fill("{1} y {0} {x} {", &[&"a", &2]), "2 y a {x} {");
        assert_eq!(fill("{10}-{1}", &[&0, &1, &2, &3, &4, &5, &6, &7, &8, &9, &"diez"]), "diez-1");
        assert_eq!(Lang::from_tag("ca-ES@valencia"), Some(Lang::Ca));
        assert_eq!(Lang::from_tag("en_US.UTF-8"), Some(Lang::En));
        assert_eq!(Lang::from_tag("es"), Some(Lang::Es));
        assert_eq!(Lang::from_tag("fr-FR"), None);
        for l in Lang::ALL {
            assert_eq!(Lang::from_tag(l.code()), Some(l));
        }
    }
}
