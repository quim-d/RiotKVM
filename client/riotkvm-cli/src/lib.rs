//! CLI de riotkvm. Códigos de salida: 0 ok, 1 error, 2 uso, 3 dongle no encontrado,
//! 4 el dongle dijo `err`, 5 fallo de E/S/timeout, 6 la persona tiene el control (o ha parado o no ha autorizado al agente).
//!
//! `run()` recibe el entorno (stdin/stdout/stderr, fábrica de transporte, listado de puertos)
//! para poder probar la CLI entera en proceso, sin hardware.

use clap::{Parser, Subcommand};
use clap_complete::Shell;
use riotkvm_core::hub::{self, ShotOpts, WaitOpts, Who};
use riotkvm_core::input::{check_secs, parse_screen, Kvm, DEFAULT_DELAY};
use riotkvm_core::script::{do_move, run_script, validate_script, Context};
use riotkvm_core::session::saved_target;
use riotkvm_core::transport::select::Choice;
use riotkvm_core::transport::{list_ports, EchoTransport, PortInfo};
use riotkvm_core::{Error, MockTransport, Result, Transport};
use serde_json::{json, Map, Value};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod owners;
mod tools;

pub type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;
pub type TransportFactory = Box<dyn Fn() -> Result<Box<dyn Transport>>>;

pub struct Env {
    pub stdin: Box<dyn Read>,
    pub stdout: SharedWriter,
    pub stderr: SharedWriter,
    /// Sustituye al transporte real (pruebas). Tiene prioridad sobre `--port`.
    pub transport_factory: Option<TransportFactory>,
    pub list_ports: Box<dyn Fn() -> Vec<PortInfo>>,
}

impl Env {
    pub fn real() -> Env {
        let w = |b: Box<dyn Write + Send>| -> SharedWriter { Arc::new(Mutex::new(b)) };
        Env {
            stdin: Box::new(std::io::stdin()),
            stdout: w(Box::new(std::io::stdout())),
            stderr: w(Box::new(std::io::stderr())),
            transport_factory: None,
            list_ports: Box::new(list_ports),
        }
    }
}

fn put(w: &SharedWriter, s: &str) {
    let mut g = w.lock().unwrap();
    let _ = g.write_all(s.as_bytes());
    let _ = g.write_all(b"\n");
    let _ = g.flush();
}

/// Segundos en la línea de órdenes: finitos y no negativos.
fn secs(s: &str) -> std::result::Result<f64, String> {
    let v: f64 = s.parse().map_err(|_| format!("{s:?} no es un número"))?;
    check_secs(v, "tiempo").map_err(|e| e.message().to_string())
}

#[derive(Parser, Debug)]
#[command(name = "riotkvm", version, about = "riotkvm: controla el dongle RiotKVM (teclado y ratón del servidor).", long_about = None)]
pub struct Cli {
    /// Puerto serie (COM5, /dev/ttyACM0), 'ble', 'mock' o 'ble-mock' (dongle BLE simulado).
    /// Por defecto: BLE si hay un dongle anunciando; si no, serie (autodetecta VID 1209:0001).
    #[arg(short, long, global = true, env = "RIOTKVM_PORT")]
    port: Option<String>,
    /// Fuerza BLE (equivale a -p ble). Con `scan`, escanea por BLE.
    #[arg(long, global = true)]
    ble: bool,
    /// Fuerza serie (sin probar BLE).
    #[arg(long, global = true, conflicts_with = "ble")]
    serial: bool,
    /// Espera máxima para conectar por BLE (s).
    #[arg(long, global = true, default_value_t = 8.0, value_name = "SEG", value_parser = secs)]
    ble_timeout: f64,
    /// Distribución de teclado del equipo DESTINO (es, us, gb, de, fr, it, pt, latam). Por defecto la guardada por la GUI (`%APPDATA%\riotkvm\layout.txt`), si no `es`.
    #[arg(short, long, global = true, env = "RIOTKVM_LAYOUT")]
    layout: Option<String>,
    /// Resolución del destino ANCHOxALTO: las coordenadas absolutas pasan a ser píxeles.
    #[arg(long, global = true, env = "RIOTKVM_SCREEN")]
    screen: Option<String>,
    /// Salida JSON en stdout (errores incluidos).
    #[arg(long = "json", global = true)]
    json: bool,
    /// Vuelca las órdenes enviadas a stderr.
    #[arg(short, long, global = true)]
    verbose: bool,
    /// Abre el dongle directamente, sin pasar por la ventana de RiotKVM ni por el servicio que mantiene el enlace (RIOTKVM_DIRECT=1).
    #[arg(long, global = true)]
    direct: bool,
    /// Si otro equipo propietario está usando el dongle, se lo quita (BLE; implica --direct).
    #[arg(long, global = true)]
    take: bool,
    /// Guarda en FILE los timestamps de cada orden (CSV: cola, escritura, respuesta, en µs) y
    /// un resumen en stderr. OJO: el fichero contiene las teclas enviadas (también contraseñas).
    #[arg(long, global = true, value_name = "FILE")]
    trace: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Lista los puertos serie y marca el dongle (VID 1209:0001). Con --ble escanea dispositivos BLE.
    Scan {
        /// (con --ble) lista TODO lo que anuncia, no solo el servicio del dongle.
        #[arg(long)]
        all: bool,
        /// (con --ble) segundos de escaneo.
        #[arg(long, default_value_t = 3.0, value_parser = secs)]
        secs: f64,
    },
    /// Dongles que se ven por Bluetooth y su estado (tuyo, en uso por otro equipo, para emparejar, de otro, firmware antiguo).
    Dongles {
        /// Segundos de escaneo.
        #[arg(long, default_value_t = 3.0, value_parser = secs)]
        secs: f64,
    },
    /// Empareja este equipo con un dongle: uno nuevo (sin propietarios) o uno con BOOT mantenido 2,5 s.
    /// Por cable (-p COMx) no hace falta BOOT.
    Pair {
        /// dongle_id (o su principio) si se ven varios en emparejamiento.
        dongle: Option<String>,
        /// Nombre de este equipo en el dongle (por defecto el del sistema, hasta 24 bytes).
        #[arg(long)]
        name: Option<String>,
        /// Espera máxima (s) a que el dongle entre en emparejamiento.
        #[arg(long, default_value_t = 60.0, value_parser = secs)]
        timeout: f64,
    },
    /// Olvida un dongle emparejado (id, principio del id o nombre). También libera su hueco en el dongle si se alcanza.
    Forget {
        dongle: String,
        /// Solo en este equipo (no intenta conectar con el dongle).
        #[arg(long)]
        local: bool,
    },
    /// Propietarios del dongle conectado. Con --quitar N quita el del hueco N (otro equipo).
    Owners {
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(0..=3))]
        quitar: Option<u8>,
    },
    /// Ping BLE con secuencia (RTT de enlace); en serie mide `status`.
    Ping {
        #[arg(short = 'n', long, default_value_t = 10)]
        count: usize,
    },
    /// Estado del dongle: host USB visto, LEDs del teclado, HID listo.
    Status,
    /// Versión y tiempos de arranque del firmware (orden `info`).
    Info,
    /// Contadores de latencia del firmware (orden `stats`; con --reset los pone a cero).
    Stats {
        #[arg(long)]
        reset: bool,
    },
    /// Escribe TEXTO en el servidor. Sin TEXTO o con '-', lee stdin.
    /// Si algo falla se detiene y dice cuántos caracteres están confirmados.
    Type {
        text: Option<String>,
        /// Pausa entre pulsaciones (s). Con 0 va lo más rápido posible: algunos programas (campos de contraseña, instaladores) pierden letras.
        #[arg(long, default_value_t = DEFAULT_DELAY, value_parser = secs)]
        delay: f64,
        /// Pulsa Enter al final, solo si todo el texto ha llegado.
        #[arg(long)]
        enter: bool,
        /// Se salta los N primeros caracteres (para reanudar un texto cortado).
        #[arg(long, default_value_t = 0, value_name = "N", conflicts_with = "fw")]
        from: usize,
        /// Usa 'type' del firmware (layout US fijo) en vez de kd/ku con el layout.
        #[arg(long)]
        fw: bool,
    },
    /// Pulsa combinaciones: riotkvm key ctrl+alt+del | riotkvm key win+r | riotkvm key f5 enter
    Key {
        #[arg(required = true)]
        combos: Vec<String>,
        /// Segundos que se mantiene cada combinación.
        #[arg(long, default_value_t = 0.0, value_parser = secs)]
        hold: f64,
        /// Solo pulsar (no soltar). Ojo: el dongle suelta todo al cerrar el puerto (fin del proceso);
        /// para mantener teclas usa una macro (`riotkvm run`) con keydown/sleep/keyup.
        #[arg(long)]
        down: bool,
        /// Solo soltar.
        #[arg(long)]
        up: bool,
    },
    /// Suelta todas las teclas y botones (por si algo se quedó pulsado).
    Release,
    /// Luz del dongle (firmware 1.2.0+, se guarda en el dongle): riotkvm led auto | off | ff8800 [--brillo 60]. Sin valor, la muestra.
    Led {
        /// auto, off o un color RRGGBB.
        valor: Option<String>,
        /// Brillo del color, 0..100 % (defecto 35, el de automático).
        #[arg(long, alias = "bright", value_parser = clap::value_parser!(u8).range(0..=100))]
        brillo: Option<u8>,
    },
    /// Nombre del dongle (firmware 1.3.0+, se guarda en el dongle; es su nombre BLE): riotkvm name Rack3. Sin valor, lo muestra.
    Name {
        /// 1..20 caracteres de A-Z a-z 0-9 . _ - (RiotKVM = el de fábrica).
        nuevo: Option<String>,
    },
    /// Mueve el ratón. Absoluto: X Y en 0..32767 (o píxeles con --screen). Relativo: dx dy.
    Mouse {
        #[arg(allow_negative_numbers = true)]
        x: f64,
        #[arg(allow_negative_numbers = true)]
        y: f64,
        /// Movimiento relativo (dx dy) en vez de posición absoluta.
        #[arg(long = "rel")]
        relative: bool,
    },
    /// Clic: riotkvm click [left|right|middle] [-n 2] [--at X Y]
    Click {
        #[arg(default_value = "left", value_parser = ["left", "right", "middle"])]
        button: String,
        #[arg(short = 'n', long, default_value_t = 1)]
        count: i64,
        /// Mueve a X Y (absoluto) antes de hacer clic.
        #[arg(long, num_args = 2, value_names = ["X", "Y"], allow_negative_numbers = true)]
        at: Option<Vec<f64>>,
        /// Botones por el ratón relativo. Es lo normal salvo que el servidor guardado en la GUI sea macOS: en Linux los del absoluto pueden no llegar.
        #[arg(long = "rel")]
        relative: bool,
        /// Botones por el ratón absoluto (lo que necesita macOS).
        #[arg(long = "abs", conflicts_with = "relative")]
        absolute: bool,
        /// Segundos entre clics múltiples.
        #[arg(long, default_value_t = 0.05, value_parser = secs)]
        interval: f64,
    },
    /// Rueda del ratón: positivo = arriba.
    Scroll {
        #[arg(allow_negative_numbers = true)]
        amount: i64,
        /// Por el ratón relativo (lo normal salvo en macOS).
        #[arg(long = "rel")]
        relative: bool,
        /// Por el ratón absoluto.
        #[arg(long = "abs", conflicts_with = "relative")]
        absolute: bool,
    },
    /// Envía una orden cruda del protocolo del dongle (depuración): riotkvm raw kd 0x04
    Raw {
        #[arg(required = true, allow_hyphen_values = true)]
        line: Vec<String>,
    },
    /// Ejecuta una macro (fichero o '-' para stdin). Se comprueba entera antes de enviar nada.
    /// Órdenes: type key keydown keyup move click down up scroll sleep delay release status raw layout mouse-mode target screen.
    Run {
        script: String,
        /// No toca el dongle: valida y muestra las órdenes que enviaría.
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value = "abs", value_parser = ["abs", "rel"])]
        mouse_mode: String,
    },
    /// Mide la latencia de ida y vuelta (status) y el caudal de órdenes en ráfaga. Con el
    /// dongle real, solo con el bloqueo del dispositivo; no inyecta teclas ni ratón.
    Bench {
        /// Número de órdenes `status` en serie (ida y vuelta).
        #[arg(short = 'n', long, default_value_t = 100)]
        count: usize,
    },
    /// Tras «la persona tomó el control mientras actuabas»: confirma que sabes cómo ha quedado la pantalla del servidor
    /// y vuelve a dejarte actuar. `riotkvm screen` ya lo confirma; esto es para cuando no hay vídeo.
    Ack,
    /// Guarda la pantalla del servidor (capturadora HDMI) en un fichero .jpg o .png. No necesita el dongle.
    Screen {
        #[arg(short, long, value_name = "FICHERO")]
        output: std::path::PathBuf,
        /// Reduce la imagen a este ancho.
        #[arg(long, default_value_t = 1920)]
        max_width: u32,
        /// Espera antes de capturar (s).
        #[arg(long, default_value_t = 0.0, value_parser = secs)]
        settle: f64,
    },
    /// Espera a que la pantalla cambie o se quede quieta. Sale con 1 si vence el plazo.
    Wait {
        #[arg(value_parser = ["change", "stable"])]
        what: String,
        #[arg(long, default_value_t = 30.0, value_parser = secs)]
        timeout: f64,
        /// (stable) segundos seguidos sin cambios.
        #[arg(long, default_value_t = 1.0, value_parser = secs)]
        quiet: f64,
    },
    /// Servicio en segundo plano que mantiene el enlace con el dongle entre órdenes. Arranca solo y termina tras 5 min sin uso.
    Daemon {
        #[command(subcommand)]
        cmd: DaemonCmd,
    },
    /// Imprime el script de autocompletado. Ej.: eval "$(riotkvm completion bash)"
    Completion { shell: Shell },
    /// Firmware del dongle: `riotkvm fw check` | `riotkvm fw flash [--file X] [--port P] [--dry-run]`
    Fw {
        #[command(subcommand)]
        cmd: tools::FwCmd,
    },
    /// microSD con Ventoy: `riotkvm sd list` | `riotkvm sd ventoy --disk diskN [--yes]`
    Sd {
        #[command(subcommand)]
        cmd: tools::SdCmd,
    },
}

#[derive(Subcommand, Debug)]
enum DaemonCmd {
    /// Atiende en primer plano (lo que arranca solo la CLI).
    Run,
    /// Quién tiene el dongle (la ventana, el servicio o nadie) y quién manda.
    Status,
    /// Cierra el servicio y suelta el dongle.
    Stop,
}

struct App<'a> {
    cli: &'a Cli,
    env: &'a mut Env,
    screen: Option<(i64, i64)>,
}

impl App<'_> {
    fn make_transport(&self, force_mock: Option<bool>) -> Result<Box<dyn Transport>> {
        if let Some(f) = &self.env.transport_factory {
            return f();
        }
        let echo = {
            let e = self.env.stderr.clone();
            let out = self.env.stdout.clone();
            let to_out = force_mock == Some(true) && !self.cli.json;
            move |l: &str| put(if to_out { &out } else { &e }, &format!("> {l}"))
        };
        if force_mock.is_some() || self.cli.port.as_deref() == Some("mock") {
            return Ok(Box::new(MockTransport::new().with_echo(echo)));
        }
        let choice = self.choice();
        let timeout = Duration::from_secs_f64(self.cli.ble_timeout);
        let shared = if self.cli.direct || self.cli.take { None } else { hub::open_shared(&choice, &who(), timeout)? };
        let t: Box<dyn Transport> = match shared {
            Some(t) => Box::new(t),
            None => riotkvm_core::transport::select::open_take(&choice, timeout, self.cli.take || riotkvm_core::transport::select::take_from_env())?,
        };
        if let Some(s) = t.security() {
            if !s.secure {
                put(&self.env.stderr, &format!("riotkvm: aviso: {}", riotkvm_core::sec::MSG_INSECURE));
            } else if s.displaced {
                put(&self.env.stderr, "riotkvm: se ha quitado el dongle a otro equipo propietario");
            }
        }
        Ok(if self.cli.verbose { Box::new(EchoTransport { inner: t, echo: Box::new(echo) }) } else { t })
    }

    fn choice(&self) -> Choice {
        if self.cli.serial {
            Choice::Serial(self.cli.port.clone())
        } else {
            Choice::parse(self.cli.port.as_deref(), self.cli.ble)
        }
    }

    /// Conexión con quien tenga (o vaya a tener) la capturadora; `None` = usarla directamente.
    fn screen_hub(&self) -> Result<Option<hub::HubTransport>> {
        if self.cli.direct || hub::direct() {
            return Ok(None);
        }
        let Ok(exe) = std::env::current_exe() else { return Ok(None) };
        hub::connect_or_spawn(&who(), &exe, &["daemon", "run", "--port", "auto"].map(String::from))
    }

    /// Dice si el dongle no se anuncia porque lo está usando otro proceso de este equipo.
    fn in_use(&self) -> Option<String> {
        if self.env.transport_factory.is_some() {
            return None;
        }
        hub::running().map(|i| if i.host == "gui" { "la ventana de RiotKVM".into() } else { "el servicio de RiotKVM (riotkvm daemon stop lo suelta)".into() })
    }

    fn emit(&mut self, data: Value, text: Option<String>) {
        if self.cli.json {
            let mut m = Map::new();
            m.insert("ok".into(), Value::Bool(true));
            if let Value::Object(o) = data {
                m.extend(o);
            }
            put(&self.env.stdout, &Value::Object(m).to_string());
        } else if let Some(t) = text {
            put(&self.env.stdout, &t);
        }
    }

    /// Abre el transporte, ejecuta y cierra (el flush final solo propaga error si el cuerpo fue bien).
    fn with_kvm<T>(&mut self, f: impl FnOnce(&mut App, &mut Kvm) -> Result<T>) -> Result<T> {
        self.with_transport(None, f)
    }

    fn with_transport<T>(&mut self, force_mock: Option<bool>, f: impl FnOnce(&mut App, &mut Kvm) -> Result<T>) -> Result<T> {
        let t = self.make_transport(force_mock)?;
        let mut kvm = Kvm::new(t, &riotkvm_core::config::effective_layout(self.cli.layout.as_deref()))?;
        let r = f(self, &mut kvm);
        // que haya llegado, no solo salido: un error del dongle posterior a la escritura daba un `ok` falso
        let fl = kvm.t.confirm();
        let trace = kvm.t.trace();
        let cl = kvm.t.close();
        if let (Some(path), Some(tr)) = (&self.cli.trace, trace) {
            if let Err(e) = std::fs::write(path, tr.to_csv()) {
                put(&self.env.stderr, &format!("riotkvm: no se pudo escribir {path}: {e}"));
            }
            let s = serde_json::to_string(&tr.summary()).unwrap_or_default();
            put(&self.env.stderr, &format!("trace: {s}"));
        }
        let v = r?;
        fl?;
        cl?;
        Ok(v)
    }
}

fn who() -> Who {
    Who::new("riotkvm (terminal)")
}

/// Clics y rueda por el ratón relativo: lo pedido o, si no, según el sistema del servidor guardado en la GUI.
fn via_rel(relative: bool, absolute: bool) -> bool {
    relative || (!absolute && saved_target().1)
}

fn not_found(app: &mut App, key: &str, list: Value, what: &str) {
    let used = app.in_use();
    let msg = match &used {
        // que haya ventana o servicio no quiere decir que lo tengan conectado: solo que, si lo tienen, no anuncia
        Some(u) => format!("{what}; si lo tiene conectado {u}, no anuncia: mira su barra de estado"),
        None => what.to_string(),
    };
    if app.cli.json {
        put(&app.env.stdout, &json!({ "ok": false, key: list, "error": msg, "code": 3, "inUseBy": used }).to_string());
    } else {
        put(&app.env.stderr, &format!("({msg})"));
    }
}

fn status_text(s: &Map<String, Value>) -> String {
    s.iter()
        .map(|(k, v)| match v {
            Value::Bool(b) => format!("{k}={}", *b as i32),
            Value::String(x) => format!("{k}={x}"),
            o => format!("{k}={o}"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn usage_err<T>(m: &str) -> Result<T> {
    Err(Error::Usage(m.into()))
}

fn dispatch(app: &mut App) -> Result<i32> {
    let cli = app.cli;
    match &cli.cmd {
        Cmd::Scan { all, secs } if cli.ble => {
            let seen = riotkvm_core::transport::ble::scan_devices(Duration::from_secs_f64(*secs), *all)?;
            let found = seen.iter().any(|s| s.ours);
            if !found && cli.json {
                not_found(app, "devices", json!(seen), "ningún dongle anunciando el servicio BLE del KVM");
            } else if cli.json {
                app.emit(json!({ "devices": seen }), None);
            } else {
                for d in &seen {
                    put(
                        &app.env.stdout,
                        &format!("{} {:<40} {:>5}  {}", if d.ours { '*' } else { ' ' }, d.id, d.rssi.map(|r| format!("{r} dBm")).unwrap_or_else(|| "?".into()), d.name.clone().unwrap_or_default()),
                    );
                }
                if !found {
                    not_found(app, "devices", Value::Null, "ningún dongle anunciando el servicio BLE del KVM");
                }
            }
            Ok(if found { 0 } else { 3 })
        }
        Cmd::Ping { count } => {
            app.with_kvm(|app, kvm| {
                let mut rtt: Vec<u64> = Vec::new();
                for _ in 0..*count {
                    rtt.push(kvm.t.ping()?.as_micros() as u64);
                }
                let st = riotkvm_core::transport::trace::Stats::from(rtt);
                let line = format!("ping x{} ({}): rtt us min={} p50={} p95={} max={}", st.n, kvm.t.name(), st.min, st.p50, st.p95, st.max);
                app.emit(json!({ "via": kvm.t.name(), "rtt_us": st }), Some(line));
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Scan { .. } => {
            let ports = (app.env.list_ports)();
            let found = ports.iter().any(|p| p.is_dongle);
            if !found && cli.json {
                not_found(app, "ports", json!(ports), "ningún dongle detectado");
            } else if cli.json {
                app.emit(json!({ "ports": ports }), None);
            } else {
                for p in &ports {
                    let mark = if p.is_dongle { '*' } else { ' ' };
                    let vp = match (p.vid, p.pid) {
                        (Some(v), Some(i)) => format!("{v:04X}:{i:04X}"),
                        _ => "----:----".into(),
                    };
                    put(&app.env.stdout, &format!("{mark} {:<10} {vp}  {}", p.port, p.description));
                }
                if !found {
                    not_found(app, "ports", Value::Null, "ningún dongle detectado");
                }
            }
            Ok(if found { 0 } else { 3 })
        }
        Cmd::Status => {
            app.with_kvm(|app, kvm| {
                let s = kvm.status()?;
                let text = status_text(&s);
                app.emit(Value::Object(s), Some(text));
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Info | Cmd::Stats { .. } => {
            app.with_kvm(|app, kvm| {
                let r = match &cli.cmd {
                    Cmd::Stats { reset } => kvm.stats(*reset)?,
                    _ => kvm.info()?,
                };
                app.emit(json!({ "reply": r }), Some(r.clone()));
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Type { text, delay, enter, from, fw } => {
            app.with_kvm(|app, kvm| {
                let s = match text.as_deref() {
                    None | Some("-") => {
                        let mut b = Vec::new();
                        app.env.stdin.read_to_end(&mut b).map_err(|e| Error::Transport(format!("stdin: {e}")))?;
                        String::from_utf8_lossy(&b).into_owned()
                    }
                    Some(t) => t.to_string(),
                };
                let mut typed = s.chars().count();
                if *fw {
                    kvm.type_text_firmware(&s)?;
                } else {
                    typed = kvm.type_from(&s, *delay, *from)?.chars;
                }
                if *enter {
                    // aparte: solo si el texto entero está confirmado
                    kvm.tap(0x28, 0)?;
                    typed += 1;
                }
                let confirm = kvm.t.confirm()?;
                if cli.verbose && confirm == riotkvm_core::transport::Confirm::Dongle {
                    put(&app.env.stderr, "nota: lo ha recibido el dongle; que el PC lo haya recogido solo lo confirma el firmware 1.4.0 o posterior por BLE");
                }
                app.emit(json!({ "typed": typed, "confirmedBy": confirm.name() }), None);
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Key { combos, hold, down, up } => {
            app.with_kvm(|app, kvm| {
                if *down && *up {
                    return usage_err("--down y --up son excluyentes");
                }
                for c in combos {
                    if *down {
                        kvm.key_down_name(c)?;
                    } else if *up {
                        kvm.key_up_name(c)?;
                    } else {
                        kvm.press(c, *hold)?;
                    }
                }
                app.emit(json!({ "keys": combos }), None);
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Led { valor, brillo } => {
            let want = match valor.as_deref() {
                None => {
                    if brillo.is_some() {
                        return Err(Error::Usage("--brillo necesita un color: riotkvm led ff8800 --brillo 60".into()));
                    }
                    None
                }
                Some(v) => Some(match (riotkvm_core::Led::parse(v)?, *brillo) {
                    (riotkvm_core::Led::Color { rgb, .. }, Some(b)) => riotkvm_core::Led::Color { rgb, bright: b },
                    (_, Some(_)) => return Err(Error::Usage("--brillo solo vale con un color (no con auto/off)".into())),
                    (l, None) => l,
                }),
            };
            app.with_kvm(|app, kvm| {
                if let Some(l) = want {
                    kvm.set_led(l)?;
                }
                // confirma con `info`: un firmware viejo no publica `led=` (por BLE su ERR puede llegar tarde)
                let cur = kvm.led()?.ok_or_else(|| Error::Device(riotkvm_core::led::UNSUPPORTED.into()))?;
                let shown = want.unwrap_or(cur); // BLE: INFO puede leerse antes de que el dongle aplique SET_LED
                app.emit(json!({ "led": shown.to_string() }), Some(format!("luz: {shown}")));
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Name { nuevo } => {
            let want = nuevo.as_deref().map(riotkvm_core::name::validate).transpose()?;
            app.with_kvm(|app, kvm| {
                let shown = match &want {
                    // BLE: INFO puede leerse antes de que el dongle aplique SET_NAME: vale lo enviado
                    Some(n) => kvm.set_name(n)?,
                    None => kvm.dongle_name()?.ok_or_else(|| Error::Device(riotkvm_core::name::UNSUPPORTED.into()))?,
                };
                app.emit(json!({ "name": shown }), Some(format!("nombre: {shown}")));
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Release => {
            app.with_kvm(|app, kvm| {
                kvm.release_all()?;
                app.emit(json!({ "released": true }), None);
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Mouse { x, y, relative } => {
            let screen = app.screen;
            app.with_kvm(|app, kvm| {
                do_move(kvm, *x, *y, *relative, screen)?;
                app.emit(json!({ "x": x, "y": y, "relative": relative }), None);
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Click { button, count, at, relative, absolute, interval } => {
            let screen = app.screen;
            app.with_kvm(|app, kvm| {
                if let Some(a) = at {
                    do_move(kvm, a[0], a[1], false, screen)?;
                }
                kvm.click(button, *count, via_rel(*relative, *absolute), *interval)?;
                app.emit(json!({ "button": button, "count": count }), None);
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Scroll { amount, relative, absolute } => {
            app.with_kvm(|app, kvm| {
                kvm.scroll(*amount, via_rel(*relative, *absolute))?;
                app.emit(json!({ "scroll": amount }), None);
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Raw { line } => {
            app.with_kvm(|app, kvm| {
                let reply = kvm.raw(&line.join(" "))?;
                app.emit(json!({ "reply": reply }), Some(reply.clone()));
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Run { script, dry_run, mouse_mode } => {
            let text = if script == "-" {
                let mut b = Vec::new();
                app.env.stdin.read_to_end(&mut b).map_err(|e| Error::Usage(format!("stdin: {e}")))?;
                String::from_utf8_lossy(&b).into_owned()
            } else {
                std::fs::read(script)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .map_err(|e| Error::Usage(format!("no se pudo leer el script {script:?}: {e}")))?
            };
            let screen = app.screen;
            let set = |ctx: &mut Context| {
                ctx.relative = mouse_mode == "rel";
                ctx.screen = screen;
                ctx.clicks_via_rel = saved_target().1;
                ctx.delay = DEFAULT_DELAY;
            };
            {
                // antes de conectar siquiera
                let mut k = Kvm::new(Box::new(MockTransport::new()), &riotkvm_core::config::effective_layout(cli.layout.as_deref()))?;
                let mut ctx = Context::new(&mut k);
                set(&mut ctx);
                validate_script(&ctx, &text)?;
            }
            let results = app.with_transport(if *dry_run { Some(true) } else { None }, |app, kvm| {
                if *dry_run {
                    kvm.set_sleep(|_| {});
                }
                let mut ctx = Context::new(kvm);
                set(&mut ctx);
                let err = app.env.stderr.clone();
                let mut step = move |n: usize, tok: &[String]| put(&err, &format!("# {n}: {}", tok.join(" ")));
                let r = run_script(&mut ctx, &text, if cli.verbose { Some(&mut step) } else { None });
                let results = std::mem::take(&mut ctx.results);
                r.map(|_| results)
            })?;
            let list: Vec<Value> = results.iter().map(|(c, v)| json!({ "cmd": c, "value": v })).collect();
            let txt = results
                .iter()
                .map(|(c, v)| match v {
                    Value::String(s) => format!("{c}: {s}"),
                    Value::Object(m) => format!("{c}: {}", status_text(m)),
                    o => format!("{c}: {o}"),
                })
                .collect::<Vec<_>>()
                .join("\n");
            app.emit(json!({ "results": list }), if txt.is_empty() { None } else { Some(txt) });
            Ok(0)
        }
        Cmd::Bench { count } => {
            app.with_kvm(|app, kvm| {
                let mut rtt: Vec<u64> = Vec::with_capacity(*count);
                let t0 = Instant::now();
                for _ in 0..*count {
                    let t = Instant::now();
                    kvm.raw("status")?;
                    rtt.push(t.elapsed().as_micros() as u64);
                }
                let total = t0.elapsed();
                let st = riotkvm_core::transport::trace::Stats::from(rtt);
                let line = format!(
                    "status x{}: rtt us min={} p50={} p95={} p99={} max={}  ({:.0} ord/s en serie)",
                    st.n,
                    st.min,
                    st.p50,
                    st.p95,
                    st.p99,
                    st.max,
                    *count as f64 / total.as_secs_f64().max(1e-9)
                );
                app.emit(json!({ "rtt_us": st, "elapsed_s": total.as_secs_f64() }), Some(line));
                Ok(())
            })?;
            Ok(0)
        }
        Cmd::Screen { output, max_width, settle } => {
            let png = output.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"));
            let o = ShotOpts { max_width: *max_width, png, quality: 85, settle_ms: (settle * 1000.0) as u64 };
            let s = match app.screen_hub()? {
                Some(mut h) => h.shot(&o)?,
                None => hub::Screen::shot(&riotkvm_video::shot::OwnScreen::default(), &o)?,
            };
            std::fs::write(output, &s.data).map_err(|e| Error::Usage(format!("no se pudo escribir {}: {e}", output.display())))?;
            app.emit(
                json!({ "file": output, "width": s.size.0, "height": s.size.1, "sourceWidth": s.source.0, "sourceHeight": s.source.1, "ageMs": s.age_ms, "source": s.desc, "black": s.black }),
                Some(format!("{}: {}x{}, hace {} ms", output.display(), s.size.0, s.size.1, s.age_ms)),
            );
            if s.black && !cli.json {
                put(&app.env.stderr, &format!("riotkvm: {}", hub::BLACK_NOTE));
            }
            Ok(0)
        }
        Cmd::Ack => {
            let done = match hub::connect(None, &who())? {
                Some(mut h) => {
                    h.ack()?;
                    true
                }
                None => false,
            };
            app.emit(json!({ "ack": done }), Some(if done { "confirmado: puedes seguir" } else { "nadie comparte el dongle: no hay nada que confirmar" }.into()));
            Ok(0)
        }
        Cmd::Wait { what, timeout, quiet } => {
            let o = WaitOpts { change: what == "change", timeout: timeout.min(3600.0), quiet: *quiet };
            let done = match app.screen_hub()? {
                Some(mut h) => h.wait_screen(&o)?,
                None => hub::Screen::wait(&riotkvm_video::shot::OwnScreen::default(), &o, &|| false)?,
            };
            if cli.json {
                put(&app.env.stdout, &json!({ "ok": done, "wait": what }).to_string());
            } else if !done {
                put(&app.env.stderr, &format!("riotkvm: la pantalla no {} en {} s", if o.change { "ha cambiado" } else { "se ha quedado quieta" }, o.timeout));
            }
            Ok(if done { 0 } else { 1 })
        }
        Cmd::Daemon { cmd } => match cmd {
            DaemonCmd::Run => {
                let ran = hub::run_daemon(hub::DaemonOpts::new(app.choice()), Arc::new(riotkvm_video::shot::OwnScreen::default()))?;
                if !ran {
                    put(&app.env.stderr, "riotkvm: ya hay otro proceso compartiendo el dongle");
                }
                Ok(if ran { 0 } else { 1 })
            }
            DaemonCmd::Status => {
                match hub::connect(None, &who())? {
                    Some(mut h) => {
                        let (i, st) = (h.info.clone(), h.state()?);
                        let text = format!(
                            "{} (pid {}, versión {}); control: {}",
                            if i.host == "gui" { "la ventana de RiotKVM" } else { "servicio en segundo plano" },
                            i.pid,
                            i.version,
                            match st["control"].as_str() {
                                Some("agent") => "libre para los agentes",
                                Some("stopped") => "la persona ha parado a los agentes",
                                _ => "la persona",
                            }
                        );
                        app.emit(json!({ "running": true, "host": i.host, "pid": i.pid, "version": i.version, "control": st["control"], "private": st["private"] }), Some(text));
                    }
                    None => app.emit(json!({ "running": false }), Some("nadie tiene el dongle abierto".into())),
                }
                Ok(0)
            }
            DaemonCmd::Stop => {
                let stopped = match hub::connect(None, &who())? {
                    Some(mut h) => {
                        h.quit()?;
                        true
                    }
                    None => false,
                };
                app.emit(json!({ "stopped": stopped }), Some(if stopped { "servicio parado" } else { "no había ningún servicio" }.into()));
                Ok(0)
            }
        },
        Cmd::Dongles { secs } => owners::dongles(app, *secs),
        Cmd::Pair { dongle, name, timeout } => owners::pair(app, dongle.as_deref(), name.as_deref(), *timeout),
        Cmd::Forget { dongle, local } => owners::forget(app, dongle, *local),
        Cmd::Owners { quitar } => owners::owners(app, *quitar),
        Cmd::Fw { cmd } => tools::fw(app, cmd),
        Cmd::Sd { cmd } => tools::sd(app, cmd),
        Cmd::Completion { shell } => {
            use clap::CommandFactory;
            let mut buf: Vec<u8> = Vec::new();
            clap_complete::generate(*shell, &mut Cli::command(), "riotkvm", &mut buf);
            put(&app.env.stdout, String::from_utf8_lossy(&buf).trim_end());
            Ok(0)
        }
    }
}

/// Ejecuta la CLI y devuelve el código de salida.
pub fn run<I, T>(args: I, env: &mut Env) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match Cli::try_parse_from(args) {
        Ok(c) => c,
        Err(e) => {
            let code = e.exit_code();
            let msg = e.render().to_string();
            put(if e.use_stderr() { &env.stderr } else { &env.stdout }, msg.trim_end());
            return code;
        }
    };
    let screen = match cli.screen.as_deref().map(parse_screen).transpose() {
        Ok(s) => s,
        Err(e) => {
            put(&env.stderr, &format!("error: {e}"));
            return 2;
        }
    };
    let json = cli.json;
    let mut app = App { cli: &cli, env, screen };
    match dispatch(&mut app) {
        Ok(code) => code,
        Err(e) => {
            if json {
                put(&app.env.stdout, &json!({ "ok": false, "error": e.message(), "code": e.exit_code() }).to_string());
            } else {
                put(&app.env.stderr, &format!("riotkvm: error: {e}"));
            }
            e.exit_code()
        }
    }
}
