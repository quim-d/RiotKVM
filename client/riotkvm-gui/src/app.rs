//! Ventana principal: vídeo + captura de teclado/ratón + barra de estado.
//!
//! Hilos: UI (este) · `riotkvm-session` (dueño del `Kvm`) · `riotkvm-io` (puerto) · `riotkvm-video` · `riotkvm-hook`.
//! El hilo de UI solo traduce eventos a `Cmd` y hace `send`; nunca espera al dongle.

use crate::dlog::{BUTTONS, ERRORS, KEYS, MOVES};
use crate::i18n::{t, t_or};
use crate::icons::{self, Icon};
use crate::{dlog, hook, kit, theme, tf};
use riotkvm_core::input::abs_from_pixels;
use std::sync::atomic::Ordering::Relaxed;
use riotkvm_core::session::{Cmd, Event, PasteJob, Session, TargetOs};
use riotkvm_core::transport::LinkState;
use riotkvm_video::{Frame, Latest, Mode, Source};
use eframe::egui::{self, Color32, Key, PointerButton, Pos2, Rect, Sense, TextureHandle, TextureOptions, Vec2};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MouseMode {
    Absolute,
    Relative,
}

/// Modo de ratón elegido por la persona. `Auto`: absoluto, y relativo mientras el dongle avise de BIOS (`boot`), que es
/// justo cuando el absoluto no funciona. Se guarda en `mouse.txt`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MousePref {
    Auto,
    Abs,
    Rel,
}

impl MousePref {
    fn load() -> MousePref {
        match riotkvm_core::config::load("mouse.txt").as_deref().map(str::trim) {
            Some("abs") => MousePref::Abs,
            Some("rel") => MousePref::Rel,
            _ => MousePref::Auto,
        }
    }
    fn save(self) {
        riotkvm_core::config::save("mouse.txt", match self {
            MousePref::Auto => "auto",
            MousePref::Abs => "abs",
            MousePref::Rel => "rel",
        });
    }
}

/// Panel lateral abierto (uno a la vez; el vídeo se estrecha y sigue a la vista).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Drawer {
    Video,
    Paste,
    Settings,
    Tools,
    Terminal,
}

/// Fuente de vídeo en marcha; se reinicia al cambiar de modo (1080p30 <-> 720p60...).
pub struct VideoCtl {
    pub source: Source,
    pub mode: Mode,
    pub desc: String,
    pub latest: Arc<Latest>,
    /// Copia de los cuadros para los agentes (la misma al cambiar de fuente).
    pub tap: Arc<riotkvm_video::shot::Tap>,
    ctx: egui::Context,
}

impl VideoCtl {
    pub fn start(source: Source, desc: String, mode: Mode, ctx: egui::Context) -> VideoCtl {
        VideoCtl::start_with(source, desc, mode, ctx, riotkvm_video::shot::Tap::new())
    }
    fn start_with(source: Source, desc: String, mode: Mode, ctx: egui::Context, tap: Arc<riotkvm_video::shot::Tap>) -> VideoCtl {
        let latest = Latest::new();
        latest.set_tap(tap.clone());
        let c = ctx.clone();
        latest.set_notify(move || c.request_repaint());
        let _ = riotkvm_video::start(&source, &mode, latest.clone());
        VideoCtl { source, mode, desc, latest, tap, ctx }
    }
    pub fn ctx_clone(&self) -> egui::Context {
        self.ctx.clone()
    }

    /// Cambia de fuente en caliente: para el stream anterior (libera el dispositivo) y abre el nuevo; si falla, reintenta cada 2 s.
    pub fn switch(&mut self, source: Source, desc: String, mode: Mode) {
        self.latest.stop();
        *self = VideoCtl::start_with(source, desc, mode, self.ctx.clone(), self.tap.clone());
    }
    pub fn restart(&mut self, mode: Mode) {
        self.latest.stop(); // el hilo antiguo termina solo (no se espera)
        *self = VideoCtl::start_with(self.source.clone(), self.desc.clone(), mode, self.ctx.clone(), self.tap.clone());
    }
}

/// Modos ofrecidos en el desplegable (MJPEG: el único formato que da 30-60 fps en esta capturadora). Etiqueta = clave de `i18n`.
pub const VIDEO_MODES: &[(&str, u32, u32, u32)] = &[("vid.m1080", 1920, 1080, 30), ("vid.m720_60", 1280, 720, 60), ("vid.m720_30", 1280, 720, 30)];

fn mode_path() -> Option<std::path::PathBuf> {
    Some(riotkvm_core::config::state_dir()?.join("video_mode.txt"))
}

/// Última resolución elegida en el desplegable ("WxH@fps").
pub fn load_video_mode() -> Option<(u32, u32, u32)> {
    let s = std::fs::read_to_string(mode_path()?).ok()?;
    let (r, f) = s.trim().split_once('@')?;
    let (w, h) = r.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?, f.parse().ok()?))
}

fn save_video_mode(w: u32, h: u32, fps: u32) {
    if let Some(p) = mode_path() {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, format!("{w}x{h}@{fps}"));
    }
}

/// Cuánto se ve un aviso en la barra de estado.
const NOTE_FOR: Duration = Duration::from_secs(25);
/// Cuánto se ve un error del dongle en la barra de estado.
const DEV_ERR_FOR: Duration = Duration::from_secs(6);
/// Sin vídeo, cada cuánto se vuelven a enumerar las capturadoras por si aparece una.
const DEV_RESCAN: Duration = Duration::from_secs(4);
/// Repintado de fondo sin nada que esperar: lo que cambia por sí solo (enlace, vídeo, agentes, terminal) ya despierta
/// la ventana; esto solo recoge lo que se escape.
const IDLE_TICK: Duration = Duration::from_secs(1);

/// Textos de más de esto piden confirmación antes de teclearse (configurable: "confirmar siempre").
const CONFIRM_OVER: usize = 500;

/// Ajustes del pegado, persistidos en `%APPDATA%\riotkvm\paste.txt`.
#[derive(Clone, Copy, PartialEq)]
struct PasteCfg {
    /// "teclas físicas": posición US, sin depender del layout del servidor (BIOS).
    physical: bool,
    per_key_ms: u32,
    confirm_always: bool,
}

impl PasteCfg {
    fn load() -> PasteCfg {
        let mut c = PasteCfg { physical: false, per_key_ms: 5, confirm_always: false };
        if let Some(t) = riotkvm_core::config::load("paste.txt") {
            for l in t.lines() {
                match l.split_once('=') {
                    Some(("physical", v)) => c.physical = v.trim() == "1",
                    Some(("ms", v)) => c.per_key_ms = v.trim().parse().unwrap_or(5).min(200),
                    Some(("confirm", v)) => c.confirm_always = v.trim() == "1",
                    _ => {}
                }
            }
        }
        c
    }
    fn save(&self) {
        riotkvm_core::config::save("paste.txt", &format!("physical={}\nms={}\nconfirm={}\n", self.physical as u8, self.per_key_ms, self.confirm_always as u8));
    }
}

struct Pending {
    text: String,
    bad: Vec<char>,
    layout: String,
}

enum Action {
    Keys(String),
    Repeat,
    PasteClip,
    PasteText,
    ConfirmPaste,
    CancelPending,
    StopJob,
}

pub struct Options {
    /// Modos MJPEG (ancho, alto, fps) de la fuente inicial (vacío = desconocidos: se ofrece la lista fija).
    pub modes: Vec<(u32, u32, u32)>,
    /// Preferencia de fuente en curso ("auto", "none" o nombre del dispositivo).
    pub src_pref: String,
    /// Aviso al arrancar (p. ej. la capturadora guardada ya no está).
    pub video_note: Option<String>,
    pub layout: String,
    pub paste_chord: hook::PasteChord,
    pub mouse: MouseMode,
    pub hook: bool,
    pub transport_desc: String,
    /// Captura de pantalla automática (verificación): (retraso, ruta).
    pub shot: Option<(Duration, std::path::PathBuf)>,
    pub exit_after: Option<Duration>,
    pub start_captured: bool,
    /// Compartir el dongle y la pantalla con los agentes por el socket local.
    pub share: bool,
    /// Control del dongle BLE (pestaña Dongles). `None` = serie o mock.
    pub ble_ctl: Option<std::sync::Arc<riotkvm_core::transport::ble::BleCtl>>,
    pub choice: riotkvm_core::transport::select::Choice,
}

pub struct App {
    session: Session,
    video: VideoCtl,
    opts: Options,
    tex: Option<TextureHandle>,
    /// Última imagen entregada a la textura del vídeo: cuando egui ya la ha subido a la GPU vuelve a ser solo nuestra y su
    /// `Vec<Color32>` se reutiliza para el cuadro siguiente (sin reservar ~3,7 MB por cuadro a 720p).
    vimg: Option<Arc<egui::ColorImage>>,
    vsize: (u32, u32),
    /// Zona del vídeo con imagen (sin franjas negras): el ratón absoluto se reparte sobre ella.
    area: riotkvm_video::bars::Area,
    /// Última zona detectada y cuándo: se adopta cuando sale igual dos veces seguidas.
    area_seen: (Option<riotkvm_video::bars::Area>, Instant),
    /// Desde cuándo llegan cuadros enteros en negro (#6): señal sin imagen (BIOS, pantalla apagada o en reposo).
    black_since: Option<Instant>,
    /// Alto de la pestaña del vídeo en el último fotograma (para ceñir pestaña y marco a la imagen).
    tab_h: f32,
    /// Modo del dongle pendiente de confirmar (A, B o C).
    mode_ask: Option<char>,
    /// Ancho de las zonas central y derecha de la barra superior en el último fotograma (para centrar la central).
    bar_w: (f32, f32, f32),
    mode: MouseMode,
    captured: bool,
    hook_ok: bool,
    link: LinkState,
    /// (host USB, hid listo, LEDs, SD, modo A/B/C, boot protocol)
    status: Option<(bool, bool, u8, bool, Option<String>, bool)>,
    rtt_us: Option<u64>,
    dev_err: Option<(String, Instant)>,
    // vídeo
    frames: u32,
    fps_t: Instant,
    fps: f32,
    age_ms: f32,
    age_end_ms: f32,
    last_arrived: Option<Instant>,
    last_stat_log: Instant,
    dec_ms: f32,
    // entrada
    mods_prev: egui::Modifiers,
    held: u8,
    wheel_acc: f32,
    rel_acc: Vec2,
    started: Instant,
    shot_done: bool,
    skull: Option<TextureHandle>,
    mode_icons: Vec<(&'static str, TextureHandle)>,
    // fuente de vídeo
    devices: Vec<riotkvm_video::DeviceInfo>,
    dev_rx: Option<std::sync::mpsc::Receiver<Vec<riotkvm_video::DeviceInfo>>>,
    modes: Vec<(u32, u32, u32)>,
    /// Cambio de fuente a medias: espera a conocer los modos del dispositivo nuevo antes de abrirlo.
    switching: Option<(Source, String, std::sync::mpsc::Receiver<Vec<(u32, u32, u32)>>)>,
    src_pref: String,
    last_dev_refresh: Instant,
    // distribución del teclado del servidor, pegado y envío de teclas
    layout: String,
    paste: PasteCfg,
    drawer: Option<Drawer>,
    mouse_pref: MousePref,
    /// Paleta «Enviar teclas» abierta y lo escrito en ella.
    palette: bool,
    pal_q: String,
    paste_text: String,
    pending: Option<Pending>,
    job: Option<(String, usize, usize)>,
    note: Option<(String, Instant, bool)>,
    rep_combo: String,
    rep_interval: u32,
    rep_secs: f32,
    settings: crate::settings::Settings,
    termp: crate::termpanel::TermPanel,
    upd: crate::updates::Updates,
    /// Firmware del dongle conectado (de `info`).
    fw: Option<riotkvm_core::FwVersion>,
    tools: crate::tools::Tools,
    /// Enlace BLE en claro (firmware anterior a 1.5.0): aviso en la barra de estado.
    insecure: bool,
    share: crate::share::Share,
}

/// Combinaciones que el SO local intercepta o son incómodas de teclear. Las etiquetas pasan por `i18n::t_or`
/// (Supr/Del, RePág/PgUp...); las que no están en la tabla se muestran tal cual.
const KEYS_SYSTEM: &[(&str, &str)] = &[
    ("Ctrl+Alt+Supr / Del", "ctrl+alt+del"),
    ("Ctrl+Shift+Esc", "ctrl+shift+esc"),
    ("Ctrl+Esc", "ctrl+esc"),
    ("Win", "win"),
    ("Win+R", "win+r"),
    ("Win+L", "win+l"),
    ("Win+D", "win+d"),
    ("Alt+Tab", "alt+tab"),
    ("Alt+Esc", "alt+esc"),
    ("Alt+F4", "alt+f4"),
    ("Impr Pant", "printscreen"),
    ("Alt+SysRq (luego la tecla de orden)", "alt+sysrq"),
];
const KEYS_TTY: &[(&str, &str)] = &[
    ("Ctrl+Alt+F1", "ctrl+alt+f1"),
    ("Ctrl+Alt+F2", "ctrl+alt+f2"),
    ("Ctrl+Alt+F3", "ctrl+alt+f3"),
    ("Ctrl+Alt+F4", "ctrl+alt+f4"),
    ("Ctrl+Alt+F5", "ctrl+alt+f5"),
    ("Ctrl+Alt+F6", "ctrl+alt+f6"),
    ("Ctrl+Alt+F7", "ctrl+alt+f7"),
    ("Ctrl+Alt+Retroceso", "ctrl+alt+backspace"),
    ("Ctrl+Alt+Supr / Del", "ctrl+alt+del"),
];
const KEYS_BIOS: &[(&str, &str)] = &[
    ("F1", "f1"),
    ("F2", "f2"),
    ("F3", "f3"),
    ("F4", "f4"),
    ("F5", "f5"),
    ("F6", "f6"),
    ("F7", "f7"),
    ("F8", "f8"),
    ("F9", "f9"),
    ("F10", "f10"),
    ("F11", "f11"),
    ("F12", "f12"),
    ("Esc", "esc"),
    ("Supr", "del"),
    ("Insert", "insert"),
    ("Enter", "enter"),
    ("Tab", "tab"),
    ("RePág", "pageup"),
    ("AvPág", "pagedown"),
];

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, session: Session, video: VideoCtl, opts: Options) -> App {
        let ctx = cc.egui_ctx.clone();
        let hook_ok = opts.hook && hook::install(session.tx.clone(), {
            let c = ctx.clone();
            move || c.request_repaint()
        });
        let mode = opts.mouse;
        let start_captured = opts.start_captured;
        let share = crate::share::Share::new(opts.share, session.tx.clone(), video.tap.clone(), &ctx);
        let mut app = App {
            share,
            session,
            video,
            opts,
            tex: None,
            vimg: None,
            vsize: (0, 0),
            area: [0, 0, 0, 0],
            area_seen: (None, Instant::now()),
            black_since: None,
            tab_h: 30.0,
            mode_ask: None,
            bar_w: (600.0, 300.0, 380.0),
            mode,
            captured: false,
            hook_ok,
            link: LinkState::Searching,
            status: None,
            rtt_us: None,
            dev_err: None,
            frames: 0,
            fps_t: Instant::now(),
            fps: 0.0,
            age_ms: 0.0,
            age_end_ms: 0.0,
            last_arrived: None,
            last_stat_log: Instant::now(),
            dec_ms: 0.0,
            mods_prev: egui::Modifiers::NONE,
            held: 0,
            wheel_acc: 0.0,
            rel_acc: Vec2::ZERO,
            started: Instant::now(),
            shot_done: false,
            skull: load_png(&ctx, "skull", include_bytes!("../assets/skull_64.png")),
            mode_icons: vec![
                ("CARGO", load_png(&ctx, "mA", include_bytes!("../assets/mode_A_cargo_40.png"))),
                ("BOARDING", load_png(&ctx, "mB", include_bytes!("../assets/mode_B_boarding_40.png"))),
                ("FULL", load_png(&ctx, "mC", include_bytes!("../assets/mode_C_full_40.png"))),
            ]
            .into_iter()
            .filter_map(|(n, t)| t.map(|t| (n, t)))
            .collect(),
            devices: Vec::new(),
            dev_rx: None,
            modes: Vec::new(),
            switching: None,
            src_pref: String::new(),
            last_dev_refresh: Instant::now() - Duration::from_secs(60),
            layout: String::new(),
            paste: PasteCfg::load(),
            drawer: None,
            mouse_pref: if mode == MouseMode::Relative { MousePref::Rel } else { MousePref::load() },
            palette: false,
            pal_q: String::new(),
            paste_text: String::new(),
            pending: None,
            job: None,
            note: None,
            rep_combo: "f2".into(),
            rep_interval: 250,
            rep_secs: 10.0,
            settings: crate::settings::Settings::new(),
            termp: crate::termpanel::TermPanel::new(),
            upd: crate::updates::Updates::new(),
            fw: None,
            tools: Default::default(),
            insecure: false,
        };
        app.tools.set_ble(app.opts.ble_ctl.clone(), app.opts.choice.clone());
        app.layout = riotkvm_core::layouts::canonical(&app.opts.layout).unwrap_or("es").to_string();
        app.modes = app.opts.modes.clone();
        app.src_pref = app.opts.src_pref.clone();
        if let Some(n) = app.opts.video_note.clone() {
            app.note(n, true);
        }
        if let Some(e) = app.share.error.clone() {
            app.note(e, true);
        }
        app.refresh_devices();
        // (pruebas/capturas) RIOTKVM_GUI_OPEN=keys|paste|video|agent|terminal|mode abre la paleta o ese panel al arrancar
        match riotkvm_core::config::env("GUI_OPEN").as_deref() {
            Some("keys") => app.palette = true,
            Some("paste") => app.drawer = Some(Drawer::Paste),
            Some("video") => app.drawer = Some(Drawer::Video),
            Some("agent") => {
                app.settings.show_agents();
                app.drawer = Some(Drawer::Settings);
            }
            Some("terminal") => app.drawer = Some(Drawer::Terminal),
            // confirmación del cambio de modo (a solo SD), para ver el diálogo
            Some("mode") => app.mode_ask = Some('A'),
            _ => {}
        }
        hook::set_paste_chord(app.opts.paste_chord);
        if start_captured {
            app.set_capture(&ctx, true);
        }
        app
    }

    /// Enumera cámaras en segundo plano (solo consulta: no abre ni enciende ninguna).
    fn refresh_devices(&mut self) {
        if self.dev_rx.is_some() {
            return;
        }
        self.last_dev_refresh = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        self.dev_rx = Some(rx);
        let c = self.video.ctx_clone();
        std::thread::spawn(move || {
            let _ = tx.send(riotkvm_video::list_devices());
            c.request_repaint();
        });
    }

    /// Elige una fuente ("auto", "none" o nombre): para el stream anterior, averigua los modos del nuevo (sin
    /// encenderlo) y lo abre con el modo más parecido al actual.
    fn select_source(&mut self, pref: &str) {
        let (src, warn) = riotkvm_video::source_from_pref(pref, None, &self.devices);
        let (resolved, desc) = riotkvm_video::resolve(&src);
        let (name, idx) = match (&src, &resolved) {
            (Source::None, _) => ("none".to_string(), None),
            (Source::Auto, _) => ("auto".to_string(), None),
            (Source::Native { name, index }, _) => (name.clone().unwrap_or_default(), *index),
            _ => ("auto".to_string(), None),
        };
        riotkvm_core::config::save("video_source.txt", &format!("{name}\n{}", idx.map(|i| i.to_string()).unwrap_or_default()));
        dlog!("fuente de vídeo -> {name}");
        self.src_pref = name;
        self.video.latest.stop(); // libera el dispositivo anterior ya
        self.tex = None;
        self.vsize = (0, 0);
        self.modes.clear();
        let (tx, rx) = std::sync::mpsc::channel();
        let probe = match &resolved {
            Source::Native { index: Some(i), .. } => Some(*i),
            _ => None,
        };
        let c = self.video.ctx_clone();
        std::thread::spawn(move || {
            let m = probe.map(riotkvm_video::native::modes).unwrap_or_default();
            let _ = tx.send(m);
            c.request_repaint();
        });
        self.switching = Some((resolved, desc, rx));
        if let Some(w) = warn {
            self.note(w, true);
        }
    }

    /// Termina un cambio de fuente cuando llegan los modos del dispositivo nuevo.
    fn poll_video_source(&mut self) {
        if let Some(rx) = &self.dev_rx {
            if let Ok(d) = rx.try_recv() {
                self.devices = d;
                self.dev_rx = None;
            }
        }
        // sin vídeo (error o dispositivo ausente): se vuelve a enumerar cada 4 s por si aparece
        if self.wants_rescan() && self.last_dev_refresh.elapsed() > DEV_RESCAN {
            self.refresh_devices();
        }
        let done = match &self.switching {
            Some((_, _, rx)) => rx.try_recv().ok(),
            None => None,
        };
        if let Some(modes) = done {
            if let Some((src, desc, _)) = self.switching.take() {
                let cur = (self.video.mode.w, self.video.mode.h, self.video.mode.fps);
                let chosen = riotkvm_video::pick_mode(cur, &modes).unwrap_or(cur);
                if chosen != cur {
                    self.note(tf!("vid.mode_missing", format!("{}x{}@{}", cur.0, cur.1, cur.2), format!("{}x{}@{}", chosen.0, chosen.1, chosen.2)), false);
                    save_video_mode(chosen.0, chosen.1, chosen.2);
                }
                self.modes = modes;
                let mode = Mode { w: chosen.0, h: chosen.1, fps: chosen.2, format: "mjpeg".into() };
                self.video.switch(src, desc, mode);
            }
        }
    }

    /// Sin vídeo (error o ningún dispositivo) y sin enumeración ni cambio de fuente en curso.
    fn wants_rescan(&self) -> bool {
        self.dev_rx.is_none() && self.switching.is_none() && (self.video.latest.has_error() || self.devices.is_empty())
    }

    /// Cuándo hay que volver a pintar aunque no pase nada: el próximo plazo que vence (un aviso o un error que se
    /// borran, la siguiente enumeración de capturadoras, la captura o salida automáticas) o [`IDLE_TICK`].
    fn next_wake(&self) -> Duration {
        let left = |at: Instant, d: Duration| d.checked_sub(at.elapsed());
        // vencido = ya (cero)
        let due = |at: Instant, d: Duration| Some(left(at, d).unwrap_or_default());
        let deadlines = [
            Some(IDLE_TICK),
            self.note.as_ref().and_then(|n| left(n.1, NOTE_FOR)),
            self.dev_err.as_ref().and_then(|e| left(e.1, DEV_ERR_FOR)),
            self.wants_rescan().then(|| due(self.last_dev_refresh, DEV_RESCAN)).flatten(),
            self.opts.shot.as_ref().filter(|_| !self.shot_done).and_then(|(d, _)| due(self.started, *d)),
            self.opts.exit_after.and_then(|d| due(self.started, d)),
        ];
        // un pelín después del plazo, para que al despertar ya haya vencido
        deadlines.into_iter().flatten().min().unwrap_or(IDLE_TICK) + Duration::from_millis(5)
    }

    fn note(&mut self, msg: impl Into<String>, err: bool) {
        self.note = Some((msg.into(), Instant::now(), err));
    }

    fn paste_layout(&self) -> String {
        if self.paste.physical {
            "us".into()
        } else {
            self.layout.clone()
        }
    }

    fn paste_clipboard(&mut self) {
        match crate::clip::read_text() {
            Ok(t) => self.start_paste(t),
            Err(m) => self.note(m, true),
        }
    }

    fn start_paste(&mut self, text: String) {
        if self.job.is_some() {
            self.note(t("n.busy"), true);
            return;
        }
        let n = text.chars().count();
        if n == 0 {
            self.note(t("n.empty"), true);
            return;
        }
        let layout = self.paste_layout();
        let bad = riotkvm_core::layouts::get_layout(&layout).map(|l| l.text_strokes_lossy(&text).1).unwrap_or_default();
        if self.paste.confirm_always || n > CONFIRM_OVER {
            self.pending = Some(Pending { text, bad, layout });
            return;
        }
        self.run_paste(text, layout, bad);
    }

    fn run_paste(&mut self, text: String, layout: String, bad: Vec<char>) {
        let n = text.chars().count();
        // el contenido nunca se registra: solo longitud y parámetros
        dlog!("pegar: {n} caracteres, layout {layout}, {} ms/tecla, {} no representables", self.paste.per_key_ms, bad.len());
        self.job = Some((t("job.paste").into(), 0, n));
        hook::set_blocked(true);
        if !bad.is_empty() {
            let mut seen: Vec<char> = Vec::new();
            for c in &bad {
                if !seen.contains(c) && seen.len() < 8 {
                    seen.push(*c);
                }
            }
            let list: String = seen.iter().map(|c| if c.is_control() { format!("U+{:04X}", *c as u32) } else { c.to_string() }).collect::<Vec<_>>().join(" ");
            self.note(tf!("n.bad_chars", bad.len(), layout, list), true);
        } else {
            self.note(tf!("n.typing", n), false);
        }
        self.send(Cmd::Paste(PasteJob { text, layout, per_key_ms: self.paste.per_key_ms }));
    }

    fn send_keys(&mut self, combo: &str) {
        let combo = combo.trim();
        if combo.is_empty() {
            return;
        }
        if let Ok(lay) = riotkvm_core::layouts::get_layout(&self.layout) {
            for tok in combo.split_whitespace() {
                if let Err(e) = riotkvm_core::keys::parse_combo(tok, lay) {
                    self.note(tf!("n.bad_combo", e.message()), true);
                    return;
                }
            }
        }
        dlog!("enviar teclas: {combo}");
        self.note(tf!("n.sending", combo), false);
        self.send(Cmd::Keys(combo.to_string()));
    }

    fn cancel_job(&mut self) {
        self.session.cancel_job();
        dlog!("trabajo cancelado por el usuario");
    }

    /// ¿Este evento es el atajo de pegar el portapapeles?
    fn paste_chord_hit(&self, ev: &egui::Event) -> bool {
        let egui::Event::Key { key, pressed: true, modifiers: m, repeat: false, .. } = ev else { return false };
        match self.opts.paste_chord {
            hook::PasteChord::Off => false,
            hook::PasteChord::CtrlShiftV => *key == Key::V && m.ctrl && m.shift && !m.alt,
            hook::PasteChord::CtrlAltV => *key == Key::V && m.ctrl && m.alt && !m.shift,
            hook::PasteChord::CtrlShiftInsert => *key == Key::Insert && m.ctrl && m.shift,
        }
    }

    fn apply_action(&mut self, a: Action) {
        match a {
            Action::Keys(c) => self.send_keys(&c),
            Action::Repeat => {
                let combo = self.rep_combo.trim().to_string();
                if combo.is_empty() || self.job.is_some() {
                    return;
                }
                dlog!("repetir {combo} cada {} ms durante {} s", self.rep_interval, self.rep_secs);
                self.job = Some((tf!("job.repeat", combo), 0, 0));
                self.note(tf!("n.repeating", combo, self.rep_interval, format!("{:.0}", self.rep_secs)), false);
                hook::set_blocked(true);
                self.send(Cmd::Repeat { combo, interval_ms: self.rep_interval, secs: self.rep_secs });
            }
            Action::PasteClip => self.paste_clipboard(),
            Action::PasteText => {
                let t = self.paste_text.clone();
                self.start_paste(t);
            }
            Action::ConfirmPaste => {
                if let Some(p) = self.pending.take() {
                    self.run_paste(p.text, p.layout, p.bad);
                }
            }
            Action::CancelPending => self.pending = None,
            Action::StopJob => self.cancel_job(),
        }
    }

    /// Distribución del teclado del servidor (barra "Teclado" y Ajustes): se guarda y se aplica en caliente.
    fn set_layout(&mut self, n: &'static str) {
        self.layout = n.to_string();
        riotkvm_core::config::save_layout(n);
        self.send(Cmd::SetLayout(n.to_string()));
        self.note(tf!("n.layout", riotkvm_core::layouts::layout_label(n)), false);
    }

    fn send(&self, c: Cmd) {
        riotkvm_core::latency::mark_event();
        self.session.send(c);
    }

    fn set_capture(&mut self, ctx: &egui::Context, on: bool) {
        self.set_capture_why(ctx, on, "ui")
    }

    fn set_capture_why(&mut self, ctx: &egui::Context, on: bool, why: &str) {
        if on == self.captured {
            return;
        }
        dlog!("captura {} ({why}) ratón={:?} hook={}", if on { "ON" } else { "OFF" }, self.mode, self.hook_ok);
        self.captured = on;
        hook::set_captured(on && self.hook_ok);
        hook::clear_down();
        if !on {
            self.send(Cmd::ReleaseAll);
            self.held = 0;
            self.mods_prev = egui::Modifiers::NONE;
        }
        let rel = self.mode == MouseMode::Relative;
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(!(on && rel)));
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(grab_mode(on && rel)));
    }

    fn drain_events(&mut self) {
        while let Ok(e) = self.session.events.try_recv() {
            match e {
                Event::Link(l) => {
                    dlog!("enlace: {l:?}");
                    self.tools.on_link(l.is_connected());
                    if !l.is_connected() {
                        self.insecure = false;
                        self.status = None;
                        self.rtt_us = None;
                        self.fw = None;
                    }
                    self.link = l;
                }
                Event::Firmware(v) => self.fw = v,
                Event::Status { host, hidready, leds, sd, mode, boot } => {
                    let new = Some((host, hidready, leds, sd, mode, boot));
                    if new != self.status {
                        dlog!("estado: {new:?}");
                    }
                    self.status = new;
                }
                Event::Rtt(us) => self.rtt_us = Some(us),
                Event::Job { label, done, total } => self.job = Some((label, done, total)),
                Event::JobDone { label, summary, error, cancelled } => {
                    self.job = None;
                    hook::set_blocked(false);
                    dlog!("trabajo '{label}' terminado: cancelado={cancelled} error={}", error.is_some());
                    let (msg, err) = match error {
                        Some(e) => (format!("{label}: ERROR {e}. {summary}"), true),
                        None => (format!("{label}: {summary}"), cancelled || summary.contains("NO representables")),
                    };
                    self.note(msg, err);
                }
                Event::Led(l) => self.settings.on_led(l),
                Event::Name(n) => self.tools.on_name(n),
                Event::Security(i) => {
                    dlog!("seguridad del enlace: {i:?}");
                    self.insecure = !i.secure;
                    if i.displaced {
                        self.note(t("dg.took"), false);
                    }
                    self.tools.on_security(i);
                }
                Event::Paired(r) => {
                    match &r {
                        Ok(_) => self.note(tf!("dg.paired", self.tools.dongle_name().unwrap_or("RiotKVM")), false),
                        Err(e) => self.note(tf!("dg.pair_failed", e), true),
                    }
                    self.tools.on_paired(r);
                }
                Event::Owners(r) => self.tools.on_owners(r),
                Event::DeviceError(m) => {
                    dlog::bump(&ERRORS);
                    dlog!("ERROR del dongle: {m}");
                    self.dev_err = Some((m, Instant::now()));
                }
            }
        }
    }

    fn upload_video(&mut self, ctx: &egui::Context) {
        let Some(f) = self.video.latest.take() else { return };
        let Frame { w, h, rgba, arrived, decode, .. } = f;
        if (w, h) != self.vsize {
            self.area = [0, 0, w, h];
            self.area_seen = (None, Instant::now());
        }
        if self.area_seen.1.elapsed() >= Duration::from_millis(500) {
            let a = riotkvm_video::bars::active_area(w, h, &rgba);
            if self.area_seen.0 == Some(a) && a != self.area {
                dlog!("zona con imagen del vídeo: {a:?} de {w}x{h}");
                self.area = a;
            }
            self.area_seen = (Some(a), Instant::now());
            if riotkvm_video::bars::is_black(w, h, &rgba) {
                if self.black_since.is_none() {
                    dlog!("el vídeo llega entero en negro");
                }
                self.black_since.get_or_insert_with(Instant::now);
            } else {
                self.black_since = None;
            }
        }
        // RGBA -> Color32 (con alfa 255, premultiplicado = sin premultiplicar). `Color32` va alineado a 4 y el `Vec<u8>` a 1,
        // así que no se puede reinterpretar el búfer: se copia (un memcpy) en el `Vec<Color32>` de la imagen anterior si
        // egui ya la soltó, y el RGBA vuelve al productor para el cuadro siguiente. En régimen: ninguna reserva por cuadro.
        let n = w as usize * h as usize;
        let mut pixels = self.vimg.take().and_then(|a| Arc::try_unwrap(a).ok()).map(|i| i.pixels).unwrap_or_default();
        pixels.resize(n, Color32::TRANSPARENT);
        bytemuck::cast_slice_mut::<Color32, u8>(&mut pixels).copy_from_slice(&rgba[..n * 4]);
        self.video.latest.recycle(rgba);
        let img = Arc::new(egui::ColorImage::new([w as usize, h as usize], pixels));
        self.vimg = Some(img.clone());
        match &mut self.tex {
            // mismo tamaño: se actualiza la textura que ya hay en la GPU en vez de crear otra
            Some(t) if t.size() == [w as usize, h as usize] => t.set_partial([0, 0], img, TextureOptions::LINEAR),
            Some(t) => t.set(img, TextureOptions::LINEAR),
            None => self.tex = Some(ctx.load_texture("video", img, TextureOptions::LINEAR)),
        }
        self.vsize = (w, h);
        self.age_ms = arrived.elapsed().as_secs_f32() * 1e3;
        self.last_arrived = Some(arrived);
        self.dec_ms = decode.as_secs_f32() * 1e3;
        self.frames += 1;
        let dt = self.fps_t.elapsed().as_secs_f32();
        if dt >= 1.0 {
            self.fps = self.frames as f32 / dt;
            self.frames = 0;
            self.fps_t = Instant::now();
        }
    }

    fn flush_mouse(&self, abs: &mut Option<(i64, i64)>, rel: &mut (i64, i64)) {
        if let Some((x, y)) = abs.take() {
            dlog::bump(&MOVES);
            self.send(Cmd::MouseAbs { x, y });
        }
        if *rel != (0, 0) {
            dlog::bump(&MOVES);
            self.send(Cmd::MouseRel { dx: rel.0, dy: rel.1 });
            *rel = (0, 0);
        }
    }

    /// Posición en pantalla -> coordenadas absolutas 0..32767 según la resolución mostrada.
    fn abs_at(&self, pos: Pos2, img: Rect) -> (i64, i64) {
        map_abs(pos, img, self.vsize, self.area)
    }

    fn handle_input(&mut self, ctx: &egui::Context, img: Rect, hovered_video: bool, clicked_video: bool) {
        if dlog::enabled() {
            for e in ctx.input(|i| i.events.clone()) {
                if let egui::Event::PointerButton { pos, button, pressed, .. } = e {
                    dlog!("ventana: botón {button:?} {} en {pos:?} (captura={}, vídeo={img:?})", if pressed { "down" } else { "up" }, self.captured);
                }
            }
        }
        if self.hook_ok && hook::take_paste() {
            self.paste_clipboard();
        }
        if hook::take_cancel() && self.job.is_some() {
            self.cancel_job();
        }
        if self.hook_ok && hook::take_chord_release() {
            self.set_capture_why(ctx, false, "atajo Ctrl+Shift+F12 (hook)");
        }
        let focused = ctx.input(|i| i.focused);
        if self.captured && !focused && !self.opts.start_captured {
            self.set_capture_why(ctx, false, "pérdida de foco"); // suelta todo (kall, mbr 0, mba 0)
        }
        if !self.captured {
            if clicked_video {
                self.set_capture(ctx, true);
            }
            // sin captura: Esc cancela un trabajo; atajo de pegar; Ctrl+V (texto del portapapeles de la ventana)
            let evs = ctx.input(|i| i.events.clone());
            if self.job.is_some() && evs.iter().any(|e| matches!(e, egui::Event::Key { key: Key::Escape, pressed: true, .. })) {
                self.cancel_job();
            }
            if self.drawer == Some(Drawer::Terminal) && self.termp.focused {
                return; // el teclado y el pegado son del terminal
            }
            let chord = evs.iter().any(|e| self.paste_chord_hit(e));
            if chord {
                self.paste_clipboard();
            } else {
                for e in &evs {
                    if let egui::Event::Paste(t) = e {
                        self.start_paste(t.clone());
                    }
                }
            }
            return;
        }
        let events = ctx.input(|i| i.events.clone());
        if self.job.is_some() {
            // pegado o repetición en curso: no se reenvía nada (Esc cancela); el hook ya traga las teclas
            if events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::Escape, pressed: true, .. })) {
                self.cancel_job();
            }
            return;
        }
        let rel = self.mode == MouseMode::Relative;
        let (mut pend_abs, mut pend_rel): (Option<(i64, i64)>, (i64, i64)) = (None, (0, 0));
        for ev in &events {
            // el orden respecto a teclas, botones y rueda se conserva: antes de ellos se vuelca el movimiento acumulado
            if matches!(ev, egui::Event::Key { .. } | egui::Event::PointerButton { .. } | egui::Event::MouseWheel { .. }) {
                self.flush_mouse(&mut pend_abs, &mut pend_rel);
            }
            match ev {
                egui::Event::Key { key, physical_key, pressed, repeat, modifiers, .. } => {
                    if self.paste_chord_hit(ev) {
                        self.send(Cmd::ReleaseAll);
                        self.paste_clipboard();
                        continue;
                    }
                    if *key == Key::F12 && *pressed && modifiers.ctrl && modifiers.shift {
                        self.set_capture_why(ctx, false, "atajo Ctrl+Shift+F12 (evento)");
                        return;
                    }
                    if *repeat {
                        continue; // el autorepetido lo hace el servidor
                    }
                    // Vía de respaldo por eventos de ventana: el hook traga las teclas que procesa, así que lo que llega
                    // aquí no pasó por él (hook roto o sin eventos). `claim` evita duplicados.
                    if let Some(u) = egui_hid(physical_key.unwrap_or(*key)) {
                        if !hook::claim(u, *pressed) {
                            continue;
                        }
                        dlog::bump(&KEYS);
                        dlog!("evento ventana -> Key usage={u:#04x} down={pressed}");
                        self.send(Cmd::Key { usage: u, down: *pressed });
                    }
                }
                egui::Event::Text(_) | egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_) => {}
                egui::Event::PointerMoved(p) if !rel => {
                    if img.contains(*p) || self.held != 0 {
                        pend_abs = Some(self.abs_at(*p, img)); // último valor gana; se envía una vez por fotograma
                    }
                }
                egui::Event::MouseMoved(d) if rel => {
                    self.rel_acc += *d;
                    let (dx, dy) = (self.rel_acc.x.trunc(), self.rel_acc.y.trunc());
                    self.rel_acc -= Vec2::new(dx, dy);
                    pend_rel.0 += dx as i64;
                    pend_rel.1 += dy as i64;
                }
                egui::Event::PointerButton { pos, button, pressed, .. } => {
                    let (name, bit) = match button {
                        PointerButton::Primary => ("left", 1u8),
                        PointerButton::Secondary => ("right", 2),
                        PointerButton::Middle => ("middle", 4),
                        _ => continue,
                    };
                    if *pressed && !rel && !img.contains(*pos) {
                        continue; // clic fuera del vídeo (barras): no es para el servidor
                    }
                    if *pressed {
                        self.held |= bit;
                    } else if self.held & bit == 0 {
                        continue;
                    } else {
                        self.held &= !bit;
                    }
                    if !rel {
                        let (x, y) = self.abs_at(*pos, img);
                        dlog!("botón {name} {} abs ({x},{y}) vídeo={:?}", if *pressed { "down" } else { "up" }, self.vsize);
                        self.send(Cmd::MouseAbs { x, y });
                    } else {
                        dlog!("botón {name} {} rel", if *pressed { "down" } else { "up" });
                    }
                    dlog::bump(&BUTTONS);
                    self.send(Cmd::Button { name, down: *pressed, rel });
                }
                egui::Event::MouseWheel { unit, delta, .. } if hovered_video || rel => {
                    self.wheel_acc += match unit {
                        egui::MouseWheelUnit::Line => delta.y,
                        egui::MouseWheelUnit::Page => delta.y * 10.0,
                        egui::MouseWheelUnit::Point => delta.y / 40.0,
                    };
                    let n = self.wheel_acc.trunc();
                    if n != 0.0 {
                        self.wheel_acc -= n;
                        self.send(Cmd::Wheel { amount: n as i64, rel });
                    }
                }
                _ => {}
            }
        }
        self.flush_mouse(&mut pend_abs, &mut pend_rel);
        // modificadores por diferencia de estado de la ventana (con hook sanos no hay cambios que ver)
        {
            let m = ctx.input(|i| i.modifiers);
            let p = self.mods_prev;
            for (now, before, usage) in [
                (m.ctrl, p.ctrl, 0xE0u8),
                (m.shift, p.shift, 0xE1),
                (m.alt, p.alt, 0xE2),
                (m.mac_cmd, p.mac_cmd, 0xE3),
            ] {
                if now != before && hook::claim(usage, now) {
                    dlog::bump(&KEYS);
                    dlog!("modificador ventana usage={usage:#04x} down={now}");
                    self.send(Cmd::Key { usage, down: now });
                }
            }
            self.mods_prev = m;
        }
    }
}

/// Posición del puntero sobre el rectángulo del vídeo -> 0..32767 (resolución `vsize`; si aún no hay vídeo, la del rectángulo).
/// `area`: zona del cuadro con imagen (sin franjas negras); el 0..32767 se reparte solo sobre ella.
pub fn map_abs(pos: Pos2, img: Rect, vsize: (u32, u32), area: riotkvm_video::bars::Area) -> (i64, i64) {
    let (vw, vh) = if vsize.0 > 1 { (vsize.0 as i64, vsize.1 as i64) } else { (img.width() as i64, img.height() as i64) };
    let px = (pos.x - img.min.x) / img.width().max(1.0) * vw as f32;
    let py = (pos.y - img.min.y) / img.height().max(1.0) * vh as f32;
    let area = if area[2] > area[0] && area[3] > area[1] && area[2] as i64 <= vw && area[3] as i64 <= vh { area } else { [0, 0, vw as u32, vh as u32] };
    let (x, y, aw, ah) = riotkvm_video::bars::to_area(px as f64, py as f64, area);
    abs_from_pixels(x, y, (aw as i64).max(2), (ah as i64).max(2)).unwrap_or((0, 0))
}

fn egui_hid(key: Key) -> Option<u8> {
    let n = format!("{key:?}");
    let b = n.as_bytes();
    Some(match n.as_str() {
        _ if b.len() == 1 && b[0].is_ascii_uppercase() => 0x04 + (b[0] - b'A'),
        "Num0" => 0x27,
        _ if n.starts_with("Num") && b.len() == 4 && b[3].is_ascii_digit() => 0x1E + (b[3] - b'1'),
        _ if n.starts_with('F') && n[1..].parse::<u8>().map(|v| (1..=12).contains(&v)).unwrap_or(false) => 0x3A + n[1..].parse::<u8>().unwrap() - 1,
        "Enter" => 0x28,
        "Escape" => 0x29,
        "Backspace" => 0x2A,
        "Tab" => 0x2B,
        "Space" => 0x2C,
        "Minus" => 0x2D,
        "Equals" => 0x2E,
        "OpenBracket" => 0x2F,
        "CloseBracket" => 0x30,
        "Backslash" => 0x31,
        "Semicolon" => 0x33,
        "Quote" => 0x34,
        "Backtick" => 0x35,
        "Comma" => 0x36,
        "Period" => 0x37,
        "Slash" => 0x38,
        "Insert" => 0x49,
        "Home" => 0x4A,
        "PageUp" => 0x4B,
        "Delete" => 0x4C,
        "End" => 0x4D,
        "PageDown" => 0x4E,
        "ArrowRight" => 0x4F,
        "ArrowLeft" => 0x50,
        "ArrowDown" => 0x51,
        "ArrowUp" => 0x52,
        _ => return None,
    })
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events();
        self.poll_video_source();
        self.upload_video(&ctx);
        self.tools.tick(&ctx);
        self.upd.tick(&ctx);
        // RIOTKVM_GUI_SETTINGS / RIOTKVM_GUI_TOOLS (pruebas) o un .bin arrastrado: abren su panel
        if std::mem::take(&mut self.tools.open) {
            self.drawer = Some(Drawer::Tools);
        }
        if std::mem::take(&mut self.settings.open) {
            self.drawer = Some(Drawer::Settings);
        }
        self.auto_mouse(&ctx);
        let mut action: Option<Action> = None;
        let paste_before = self.paste;

        if self.termp.trust {
            if let Some(n) = self.termp.agent_name() {
                self.share.allow_quietly(&n);
            }
        }
        if self.drawer != Some(Drawer::Terminal) {
            self.termp.focused = false;
        }
        // con el terminal abierto, ⌘+/⌘−/⌘0 son su tamaño de letra (lo hace el cajón), no el zoom de toda la ventana
        let term_open = self.drawer == Some(Drawer::Terminal);
        ctx.options_mut(|o| o.zoom_with_keyboard = !term_open);
        let mut act = self.share.shortcut(&ctx);
        if let Some(a) = self.top_bar(ui, &ctx, &mut action) {
            act = Some(a);
        }
        self.status_bar(ui, &mut action);
        if let Some(d) = self.drawer {
            self.drawer_panel(ui, &ctx, d, &mut action);
        }
        let (img_rect, hov, clicked, tab_act) = self.video_panel(ui, &ctx);
        if tab_act.is_some() {
            act = tab_act;
        }
        match act {
            Some(crate::share::Act::Release) => self.send(Cmd::ReleaseAll),
            Some(crate::share::Act::Uncapture) => self.set_capture_why(&ctx, false, "control devuelto al agente"),
            None => {}
        }
        self.share.windows(&ctx);
        if self.palette {
            self.keys_palette(&ctx, &mut action);
        }
        self.confirm_paste(&ctx, &mut action);
        self.confirm_mode(&ctx);
        if self.paste != paste_before {
            self.paste.save();
        }
        if let Some(a) = action.take() {
            self.apply_action(a);
        }
        self.handle_input(&ctx, img_rect, hov, clicked && !self.palette);

        // ---- verificación automática (--shot / --exit-after)
        if let Some((delay, path)) = self.opts.shot.clone() {
            if !self.shot_done && self.started.elapsed() >= delay {
                self.shot_done = true;
                let p = path.clone();
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| save_png(&p, &img))));
            }
        }
        if let Some(d) = self.opts.exit_after {
            if self.started.elapsed() >= d {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        if let Some(t) = self.last_arrived {
            self.age_end_ms = t.elapsed().as_secs_f32() * 1e3; // edad del cuadro mostrado al terminar de construir la UI (justo antes de presentar)
        }
        if dlog::enabled() && self.last_stat_log.elapsed() >= Duration::from_secs(1) {
            self.last_stat_log = Instant::now();
            dlog!("stats vídeo: {:.0} fps edad {:.1}→{:.1} ms dec {:.1} ms | hook_vio={} BLE {:?}", self.fps, self.age_ms, self.age_end_ms, self.dec_ms, dlog::HOOK_SEEN.load(Relaxed), riotkvm_core::latency::snapshot());
        }
        ctx.request_repaint_after(self.next_wake());
    }

    fn on_exit(&mut self) {
        dlog!("salida: soltando todo");
        hook::set_captured(false);
        self.video.latest.stop();
        self.session.send(Cmd::ReleaseAll);
    }
}

/// Asa del borde izquierdo del cajón: dice que se puede ensanchar arrastrando.
fn grip(p: &egui::Painter, panel: Rect, color: Color32) {
    let c = Pos2::new(panel.left() + 0.5, panel.center().y);
    p.rect_filled(Rect::from_center_size(c, Vec2::new(4.0, 36.0)), 2.0, color);
}

fn load_png(ctx: &egui::Context, name: &str, bytes: &[u8]) -> Option<TextureHandle> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    let ci = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw());
    Some(ctx.load_texture(name, ci, TextureOptions::NEAREST))
}

fn save_png(path: &std::path::Path, img: &egui::ColorImage) {
    let (w, h) = (img.size[0] as u32, img.size[1] as u32);
    let mut raw = Vec::with_capacity((w * h * 4) as usize);
    for p in &img.pixels {
        raw.extend_from_slice(&[p.r(), p.g(), p.b(), p.a()]);
    }
    if let Some(buf) = image::RgbaImage::from_raw(w, h, raw) {
        let _ = buf.save(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abs_mapping_corners_and_center() {
        // vídeo 1920x1080 mostrado escalado en un rectángulo 960x540 situado en (100, 50)
        let img = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(960.0, 540.0));
        assert_eq!(map_abs(Pos2::new(100.0, 50.0), img, (1920, 1080), [0, 0, 1920, 1080]), (0, 0));
        assert_eq!(map_abs(Pos2::new(1060.0, 590.0), img, (1920, 1080), [0, 0, 1920, 1080]), (32767, 32767));
        let (cx, cy) = map_abs(Pos2::new(580.0, 320.0), img, (1920, 1080), [0, 0, 1920, 1080]);
        assert!((cx - 16384).abs() <= 20 && (cy - 16384).abs() <= 20, "{cx},{cy}");
        // fuera del rectángulo se satura
        assert_eq!(map_abs(Pos2::new(0.0, 0.0), img, (1920, 1080), [0, 0, 1920, 1080]), (0, 0));
        assert_eq!(map_abs(Pos2::new(5000.0, 5000.0), img, (1920, 1080), [0, 0, 1920, 1080]), (32767, 32767));
        // con franjas negras a los lados (16:10 en 16:9), el borde de la imagen es el borde de la pantalla
        let bars = [96, 0, 1824, 1080];
        assert_eq!(map_abs(Pos2::new(100.0 + 48.0, 50.0), img, (1920, 1080), bars), (0, 0));
        assert_eq!(map_abs(Pos2::new(1060.0 - 48.0, 590.0), img, (1920, 1080), bars), (32767, 32767));
        assert_eq!(map_abs(Pos2::new(101.0, 50.0), img, (1920, 1080), bars).0, 0);
    }

    #[test]
    fn egui_key_names() {
        assert_eq!(egui_hid(Key::A), Some(0x04));
        assert_eq!(egui_hid(Key::Z), Some(0x1D));
        assert_eq!(egui_hid(Key::Num1), Some(0x1E));
        assert_eq!(egui_hid(Key::Num0), Some(0x27));
        assert_eq!(egui_hid(Key::F5), Some(0x3E));
        assert_eq!(egui_hid(Key::ArrowUp), Some(0x52));
        assert_eq!(egui_hid(Key::Delete), Some(0x4C));
    }
}

/// Modo de captura del cursor en modo relativo. macOS (winit) NO admite `Confined` (devuelve `NotSupported` y el
/// cursor sigue moviéndose por el escritorio local): allí se usa `Locked`, que lo deja quieto y sigue entregando
/// los desplazamientos crudos (`MouseMoved`). En Windows y Linux se mantiene `Confined`, que ya funcionaba.
fn grab_mode(on: bool) -> egui::CursorGrab {
    if !on {
        egui::CursorGrab::None
    } else if cfg!(target_os = "macos") {
        egui::CursorGrab::Locked
    } else {
        egui::CursorGrab::Confined
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Ventana v2 (docs/DESIGN.md §8): barra superior · pestaña y marco del vídeo · barra de estado · cajón lateral.
// ---------------------------------------------------------------------------------------------------------------

/// Atajos que se muestran como teclas dibujadas.
/// Segundos en negro antes de avisar.
const BLACK_WARN: Duration = Duration::from_secs(3);

const ESC_KEYS: &[&str] = &["Ctrl", "Shift", "F12"];
const STOP_KEYS: &[&str] = &["Ctrl", "Shift", "F11"];

/// Qué enseña la pestaña encima del vídeo.
struct TabInfo {
    color: Color32,
    /// Relleno amarillo (espera) en vez de tinte.
    warn: bool,
    neutral: bool,
    title: String,
    sub: String,
}

impl App {
    /// Modo de ratón efectivo según la preferencia y la BIOS; lo cambia en caliente si toca.
    fn auto_mouse(&mut self, ctx: &egui::Context) {
        let boot = self.status.as_ref().map(|s| s.5).unwrap_or(false);
        let want = match self.mouse_pref {
            MousePref::Auto => {
                if boot {
                    MouseMode::Relative
                } else {
                    MouseMode::Absolute
                }
            }
            MousePref::Abs => MouseMode::Absolute,
            MousePref::Rel => MouseMode::Relative,
        };
        if want != self.mode {
            self.switch_mouse(ctx, want);
            if self.mouse_pref == MousePref::Auto {
                self.note(if boot { t("n.mouse_auto_bios") } else { t("n.mouse_auto_abs") }, false);
            }
        }
    }

    fn switch_mouse(&mut self, ctx: &egui::Context, m: MouseMode) {
        self.mode = m;
        dlog!("modo de ratón -> {:?} (captura={})", self.mode, self.captured);
        if self.captured {
            // cambio en caliente: se sueltan botones y se reajusta el cursor local
            self.send(Cmd::ReleaseAll);
            self.held = 0;
            self.rel_acc = Vec2::ZERO;
            let rel = self.mode == MouseMode::Relative;
            ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(!rel));
            ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(grab_mode(rel)));
        }
    }

    fn set_mouse_pref(&mut self, ctx: &egui::Context, p: MousePref) {
        if p == self.mouse_pref {
            return;
        }
        self.mouse_pref = p;
        p.save();
        self.note(tf!("n.mouse", match p {
            MousePref::Auto => t("m.auto_t"),
            MousePref::Abs => t("m.abs_t"),
            MousePref::Rel => t("m.rel_t"),
        }), false);
        self.auto_mouse(ctx);
    }

    fn toggle_drawer(&mut self, d: Drawer) {
        self.drawer = if self.drawer == Some(d) { None } else { Some(d) };
        self.palette = false;
    }

    fn linked(&self) -> bool {
        matches!(self.link, LinkState::Connected { .. })
    }

    // ---- barra superior: marca · Capturar · ratón · acciones
    fn top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, action: &mut Option<Action>) -> Option<crate::share::Act> {
        let k = theme::tk();
        let mode_letter = self.status.as_ref().and_then(|s| s.4.clone());
        let (mode_name, mode_col) = theme::mode_style(mode_letter.as_deref());
        let turn = self.share.turn();
        let mut act = None;
        egui::Panel::top("head")
            .exact_size(58.0)
            .frame(egui::Frame::new().fill(k.surface).inner_margin(egui::Margin::symmetric(14, 0)).stroke(egui::Stroke::new(1.0, if k.hacker { mode_col } else { k.line })))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    // marca: calavera del LCD en hacker; en claro/oscuro la misma calavera en trazo, con los ojos del color del modo
                    // ojos de la calavera: rojos con el agente al mando, verdes con el dongle enlazado, apagados sin enlace
                    let eyes = if matches!(turn, Some(crate::share::Turn::Agent { .. })) {
                        k.err
                    } else if self.linked() {
                        k.ok
                    } else {
                        k.neutral
                    };
                    let eyes_tip = if matches!(turn, Some(crate::share::Turn::Agent { .. })) {
                        t("tip.eyes_agent")
                    } else if self.linked() {
                        t("tip.eyes_link")
                    } else {
                        t("tip.eyes_off")
                    };
                    let skull = if k.hacker {
                        if let Some(tex) = &self.skull {
                            let r = ui.add(egui::Image::new(tex).fit_to_exact_size(Vec2::splat(32.0)).sense(Sense::hover()));
                            let s = r.rect.width() / 64.0;
                            // centros reales de las cuencas del dibujo de 64 px (medidos en el PNG): el disco de color
                            // llena el ojo y deja visible el aro negro de la cuenca
                            for x in [20.3, 42.3] {
                                let c = r.rect.min + Vec2::new(x * s, 23.0 * s);
                                ui.painter().circle_filled(c, 5.8 * s, eyes);
                            }
                            Some(r)
                        } else {
                            None
                        }
                    } else {
                        let r = icons::show(ui, Icon::Skull, 30.0, k.ink);
                        let s = r.rect.width() / 24.0;
                        for x in [8.0, 13.0] {
                            ui.painter().rect_filled(Rect::from_min_size(r.rect.min + Vec2::new(x * s, 10.0 * s), Vec2::splat(3.0 * s)), 0.0, eyes);
                        }
                        Some(r)
                    };
                    if let Some(r) = skull {
                        r.on_hover_text(eyes_tip);
                    }
                    ui.label(egui::RichText::new("RiotKVM").font(theme::bold(16.0)).color(k.ink));
                    if k.hacker {
                        if let Some(t) = self.mode_icons.iter().find(|(n, _)| *n == mode_name).map(|(_, t)| t) {
                            ui.add(egui::Image::new(t).fit_to_exact_size(Vec2::splat(20.0)));
                        }
                    }
                    // el mismo texto en los tres temas (antes hacker decía «C · FULL»)
                    // el mismo nombre que en su menú: Full, Solo HID, Solo SD
                    let mode_label = match mode_letter.as_deref() {
                        Some("A") => t("md.a_t").to_string(),
                        Some("B") => t("md.b_t").to_string(),
                        Some(_) => t("md.c_t").to_string(),
                        None => t("top.mode_none").to_string(),
                    };
                    let _ = mode_name;
                    // el chip del modo abre el menú para cambiarlo (Full, solo HID, solo SD); pide confirmación porque el
                    // dongle se reinicia y el servidor pierde un momento lo que deja de tener
                    let r = kit::chip_menu(ui, &mode_label, mode_col, self.linked() && mode_letter.is_some());
                    let r = kit::tip(r, t("tip.mode_t"), t("tip.mode_d"), &[], "");
                    let cur_mode = mode_letter.as_deref().and_then(|m| m.chars().next());
                    egui::Popup::menu(&r).show(|ui| {
                        ui.set_width(300.0);
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for (m, title, desc) in [('C', t("md.c_t"), t("md.c_d")), ('B', t("md.b_t"), t("md.b_d")), ('A', t("md.a_t"), t("md.a_d"))] {
                            let on = cur_mode == Some(m);
                            let (_, col) = theme::mode_style(Some(&m.to_string()));
                            if kit::option_card(ui, on, col, title, desc, |ui| {
                                let (rr, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                                kit::dot(ui.painter(), rr.center(), col, on);
                            })
                            .clicked()
                                && !on
                            {
                                self.mode_ask = Some(m);
                            }
                        }
                    });
                    // avisos de versión: cliente nuevo (lleva a Ajustes › Info) y firmware nuevo (lleva a Tools)
                    if let Some(v) = self.upd.client_notice() {
                        let r = kit::Btn::new(tf!("up.chip", v)).kind(kit::Kind::Fill(k.accent, k.on_btn)).small().show(ui);
                        if kit::tip(r, &tf!("up.available", v), t("up.chip_d"), &[], "").clicked() {
                            self.settings.show_info();
                            self.drawer = Some(Drawer::Settings);
                        }
                    }
                    if let Some(v) = self.upd.firmware_notice(self.fw) {
                        let r = kit::Btn::new(tf!("up.fw_chip", v)).kind(kit::Kind::Fill(k.warn_fill, k.on_warn_fill)).small().show(ui);
                        if kit::tip(r, &tf!("up.fw_chip", v), &tf!("up.fw_chip_d", self.fw.map(|f| f.to_string()).unwrap_or_default(), v), &[], "").clicked() {
                            self.drawer = Some(Drawer::Tools);
                        }
                    }
                    // tres zonas: marca a la izquierda; en el centro todo lo que actúa sobre el servidor (ratón · Capturar
                    // · sistema | Teclas · Pegar · Vídeo); a la derecha los paneles (Terminal, privado, Ajustes, Dongle). Los anchos de las zonas son los del fotograma anterior.
                    let full = ui.max_rect();
                    let left_end = ui.cursor().min.x;
                    let (cw, rw, off) = self.bar_w;
                    let mut cap_mid = 0.0;
                    let agent_on = self.share.agent_here() || self.share.private();
                    // con poco ancho, las acciones se quedan en icono (el nombre sigue en la explicación). Por el ancho
                    // de la ventana, no por el de las zonas: al pasar a icono cambian y oscilaría
                    let compact = full.width() < if k.hacker { 1380.0 } else { 1320.0 } + if agent_on { 110.0 } else { 0.0 };
                    let icon = |i: Icon| if k.hacker && !compact { None } else { Some(i) };
                    let lbl = |s: String| if compact { String::new() } else { s };
                    // el control va centrado en el hueco entre la marca y las acciones (mismo aire a cada lado), no
                    // en la ventana: con las acciones con nombre, la zona derecha es mucho más ancha que la izquierda
                    // Capturar en el centro de la ventana (si cabe); lo demás, a sus lados
                    let mid = full.center().x;
                    let cx = (mid - off).max(left_end + 16.0).min((full.max.x - rw - 16.0 - cw).max(left_end + 16.0));
                    let center = ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_min_max(Pos2::new(cx, full.min.y), Pos2::new(full.max.x, full.max.y))).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
                        ui.spacing_mut().item_spacing.x = if compact { 6.0 } else { 8.0 };
                        // ratón y sistema del servidor: siempre a la vista (RiotKVM aún no es robusto), pero compactos y
                        // secundarios: Capturar es lo único que destaca en la barra
                        let eff = if self.mode == MouseMode::Absolute { "abs" } else { "rel" };
                        let items = [
                            // con poco ancho, solo iconos (así Capturar cabe en el centro)
                            kit::Seg { mark: kit::Mark::Icon(Icon::Mouse), label: if compact { String::new() } else { t("m.auto").to_string() }, sub: (self.mouse_pref == MousePref::Auto && !compact).then(|| eff.to_string()) },
                            kit::Seg { mark: kit::Mark::Icon(Icon::Abs), label: String::new(), sub: None },
                            kit::Seg { mark: kit::Mark::Icon(Icon::Rel), label: String::new(), sub: None },
                        ];
                        let sel = match self.mouse_pref {
                            MousePref::Auto => 0,
                            MousePref::Abs => 1,
                            MousePref::Rel => 2,
                        };
                        let (picked, resps) = kit::seg_compact(ui, &items, Some(sel));
                        for (i, r) in resps.into_iter().enumerate() {
                            let (ti, d) = [("m.auto_t", "m.auto_d"), ("m.abs_t", "m.abs_d"), ("m.rel_t", "m.rel_d")][i];
                            kit::tip(r, t(ti), t(d), &[], "");
                        }
                        if let Some(i) = picked {
                            self.set_mouse_pref(ctx, [MousePref::Auto, MousePref::Abs, MousePref::Rel][i]);
                        }

                        let os_now = self.settings.target_os();
                        let os_items: Vec<kit::Seg> = TargetOs::ALL.iter().map(|&o| kit::Seg { mark: kit::Mark::Os(o), label: String::new(), sub: None }).collect();
                        let (picked, resps) = kit::seg_compact(ui, &os_items, os_now.and_then(|o| TargetOs::ALL.iter().position(|&x| x == o)));
                        for (i, r) in resps.into_iter().enumerate() {
                            let o = TargetOs::ALL[i];
                            kit::tip(r, &tf!("os.tip_t", o.label()), t(crate::settings::os_desc(o)), &[], "");
                        }
                        if let Some(i) = picked {
                            if let Some(ch) = self.settings.pick_os(TargetOs::ALL[i]) {
                                self.apply_settings_change(ctx, ch);
                            }
                        }

                        // Capturar / Soltar / Tomar control
                        let agent = matches!(turn, Some(crate::share::Turn::Agent { .. }));
                        // mismo ancho en todos sus estados (sin las teclas del atajo: están en la explicación y en la
                        // pestaña del vídeo), para que no se mueva el centro al capturar
                        let cap_w = if k.hacker { 150.0 } else { 128.0 };
                        let cap_x0 = ui.cursor().min.x;
                        let r = if agent {
                            let r = kit::Btn::new(t("b.take")).kind(kit::Kind::Fill(k.agent, k.on_agent)).icon(Icon::Hand).min_width(cap_w).show(ui);
                            kit::tip(r, t("tip.take_t"), t("tip.take_d"), STOP_KEYS, t("tip.stop_note"))
                        } else if self.captured {
                            let r = kit::Btn::new(t("b.release")).kind(kit::Kind::Fill(k.cap, k.on_cap)).icon(Icon::Release).min_width(cap_w).show(ui);
                            kit::tip(r, t("tip.release_t"), t("tip.release_d"), ESC_KEYS, t("tip.shortcut"))
                        } else if !self.linked() {
                            let r = kit::Btn::new(t("b.nolink")).icon(Icon::Broken).enabled(false).min_width(cap_w).show(ui);
                            kit::tip(r, t("tip.nolink_t"), t("tip.nolink_d"), &[], "")
                        } else {
                            let r = kit::Btn::primary(t("b.capture")).icon(Icon::Capture).min_width(cap_w).show(ui);
                            kit::tip(r, t("tip.capture_t"), t("tip.capture_d"), ESC_KEYS, t("tip.esc_note"))
                        };
                        cap_mid = (cap_x0 + r.rect.max.x) / 2.0;
                        if r.clicked() {
                            if agent {
                                act = Some(self.share.take());
                                self.set_capture(ctx, true);
                            } else {
                                let on = !self.captured;
                                self.set_capture(ctx, on);
                            }
                        }
                        ui.add_space(6.0);
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let r = kit::Btn::ghost(lbl(if k.hacker { "> teclas".to_string() } else { t("nav.keys").to_string() }), self.palette).icon_opt(icon(Icon::Keys)).show(ui);
                        if kit::tip(r, t("nav.keys_t"), t("tip.keys"), &[], "").clicked() {
                            self.palette = !self.palette;
                            self.pal_q.clear();
                            if self.palette {
                                self.set_capture(ctx, false);
                            }
                        }
                        let chord = self.opts.paste_chord.label();
                        let chord_keys: Vec<&str> = chord.split('+').collect();
                        let r = kit::Btn::ghost(lbl(t("paste.menu").into()), self.drawer == Some(Drawer::Paste)).icon_opt(icon(Icon::Paste)).show(ui);
                        if kit::tip(r, t("pw.title"), t("tip.paste"), if self.opts.paste_chord == hook::PasteChord::Off { &[] } else { &chord_keys }, t("tip.paste_note")).clicked() {
                            self.toggle_drawer(Drawer::Paste);
                        }

                        let r = kit::Btn::ghost(lbl(t("vid.menu").into()), self.drawer == Some(Drawer::Video)).icon_opt(icon(Icon::Video)).show(ui);
                        if kit::tip(r, t("vid.menu"), t("tip.video"), &[], "").clicked() {
                            self.toggle_drawer(Drawer::Video);
                        }

                    });
                    let right = ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_min_max(Pos2::new(cx + cw + 20.0, full.min.y), full.max)).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let r = kit::Btn::ghost(lbl(t("top.tools").into()), self.drawer == Some(Drawer::Tools)).icon_opt(icon(Icon::Tools)).show(ui);
                        if kit::tip(r, t("top.tools"), t("top.tools_tip"), &[], "").clicked() {
                            self.toggle_drawer(Drawer::Tools);
                        }
                        let r = kit::Btn::ghost(lbl(t("top.settings").into()), self.drawer == Some(Drawer::Settings)).icon_opt(icon(Icon::Settings)).show(ui);
                        if kit::tip(r, t("top.settings"), t("tip.settings"), &[], "").clicked() {
                            self.toggle_drawer(Drawer::Settings);
                        }
                        if agent_on {
                            let on = self.share.private();
                            let b = if on {
                                kit::Btn::new(t("sh.private_on")).kind(kit::Kind::Fill(k.warn_fill, k.on_warn_fill)).icon(Icon::Private)
                            } else {
                                kit::Btn::ghost(lbl(t("sh.private_short").into()), false).icon(Icon::Private)
                            };
                            let r = b.show(ui);
                            if kit::tip(r, t("sh.private_now"), t("sh.private_tip"), STOP_KEYS, t("tip.stop_note")).clicked() {
                                self.share.set_private(!on);
                            }
                        }
                        let r = kit::Btn::ghost(lbl(t("top.term").into()), self.drawer == Some(Drawer::Terminal)).icon_opt(icon(Icon::Terminal)).show(ui);
                        if kit::tip(r, t("top.term"), t("tip.term"), &[], "").clicked() {
                            self.toggle_drawer(Drawer::Terminal);
                        }

                    });
                    let w = (center.response.rect.width(), right.response.rect.width(), cap_mid - center.response.rect.min.x);
                    if (w.0 - self.bar_w.0).abs() > 0.5 || (w.1 - self.bar_w.1).abs() > 0.5 || (w.2 - self.bar_w.2).abs() > 0.5 {
                        self.bar_w = w;
                        ctx.request_repaint();
                    }
                    let _ = action;
                });
            });
        act
    }

    fn tab_info(&self, turn: &Option<crate::share::Turn>) -> TabInfo {
        let k = theme::tk();
        use crate::share::Turn;
        let mk = |color, warn, neutral, title: String, sub: String| TabInfo { color, warn, neutral, title, sub };
        match turn {
            Some(Turn::Agent { name, last }) => mk(k.agent, false, false, tf!("tab.agent", name), last.clone().map(|l| tf!("tab.last", l)).unwrap_or_default()),
            Some(Turn::You { stopped: true, .. }) => mk(k.err, false, false, t("tab.stopped").into(), t("tab.stopped_sub").into()),
            Some(Turn::You { stopped: false, .. }) => mk(if self.captured { k.cap } else { k.neutral }, false, !self.captured, t("tab.you").into(), t("tab.you_sub").into()),
            None if self.captured => {
                let kbd = if self.hook_ok { t("bar.kbd_full") } else { t("bar.kbd_limited") };
                let m = if self.mode == MouseMode::Absolute { "abs" } else { "rel" };
                mk(k.cap, false, false, t("tab.captured").into(), tf!("tab.captured_sub", kbd, m))
            }
            None if !self.linked() => {
                let sub = match &self.link {
                    LinkState::Reconnecting { attempt, reason } => tf!("tab.retry", attempt, reason),
                    LinkState::Connecting => t("tab.connecting").into(),
                    _ => tf!("tab.searching", self.opts.transport_desc),
                };
                mk(k.warn_fill, true, false, t("tab.nolink").into(), sub)
            }
            None => mk(k.neutral, false, true, t("tab.free").into(), t("tab.free_sub").into()),
        }
    }

    // ---- vídeo con su pestaña de estado; devuelve (rect de la imagen, hover, clic, acción del turno)
    fn video_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) -> (Rect, bool, bool, Option<crate::share::Act>) {
        let k = theme::tk();
        let turn = self.share.turn();
        let tab = self.tab_info(&turn);
        let mut act = None;
        let mut img_rect = Rect::NOTHING;
        let (mut hov, mut clicked) = (false, false);
        egui::CentralPanel::default().frame(egui::Frame::new().fill(k.bg).inner_margin(egui::Margin { left: 16, right: 16, top: 12, bottom: 12 })).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            // pestaña y marco ceñidos a la imagen (sin bandas grises dentro del marco), centrados en el hueco
            let all = ui.available_rect_before_wrap();
            let tab_h = self.tab_h;
            let (fw, fh) = match &self.tex {
                Some(_) => {
                    let (vw, vh) = (self.vsize.0.max(1) as f32, self.vsize.1.max(1) as f32);
                    let s = ((all.width() - 4.0) / vw).min((all.height() - tab_h - 4.0) / vh).max(0.01);
                    (vw * s + 4.0, vh * s + 4.0)
                }
                None => (all.width(), all.height() - tab_h),
            };
            let block = Rect::from_min_size(Pos2::new(all.center().x - fw / 2.0, all.min.y + ((all.height() - fh - tab_h) / 2.0).max(0.0)), Vec2::new(fw, fh + tab_h));
            let tab_rect = Rect::from_min_size(block.min, Vec2::new(fw, tab_h));
            let frame_rect = Rect::from_min_size(block.min + Vec2::new(0.0, tab_h), Vec2::new(fw, fh));
            // pestaña
            let tab_resp = ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_min_size(tab_rect.min, Vec2::new(fw, 80.0))), |ui| ui.horizontal(|ui| {
                let (bg, fg) = if k.hacker {
                    (tab.color, theme::NEGRO)
                } else if tab.warn {
                    (k.warn_fill, k.on_warn_fill)
                } else if tab.neutral {
                    (theme::tint(k.neutral), k.ink)
                } else {
                    (theme::tint(tab.color), tab.color)
                };
                let cr = egui::CornerRadius { nw: k.r, ne: k.r, sw: 0, se: 0 };
                egui::Frame::new().fill(bg).corner_radius(cr).inner_margin(egui::Margin::symmetric(12, 6)).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if !k.hacker {
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 4.0, fg);
                    }
                    ui.label(egui::RichText::new(theme::case(&tab.title)).font(theme::bold(12.0)).color(fg));
                    if !tab.sub.is_empty() {
                        // recortado: un motivo largo (reintentos) no puede salirse de la pestaña; entero al pasar el ratón
                        ui.add(egui::Label::new(egui::RichText::new(&tab.sub).size(12.0).color(fg.gamma_multiply(0.85))).truncate());
                    }
                    match &turn {
                        Some(crate::share::Turn::Agent { .. }) => {
                            let stop = if k.hacker { kit::Kind::Fill(theme::NEGRO, k.err) } else { kit::Kind::Fill(k.err, if theme::current() == theme::Theme::Claro { Color32::WHITE } else { k.bg }) };
                            let r = kit::Btn::new(t("sh.stop")).kind(stop).small().keys(STOP_KEYS).show(ui);
                            if kit::tip(r, t("sh.stop"), &tf!("sh.stop_tip", crate::share::STOP_HELP), &[], "").clicked() {
                                act = Some(self.share.stop());
                            }
                            if kit::Btn::new(t("sh.take")).small().show(ui).clicked() {
                                act = Some(self.share.take());
                                self.set_capture(ctx, true);
                            }
                        }
                        Some(crate::share::Turn::You { private, .. }) => {
                            let r = kit::Btn::new(t("sh.give")).kind(kit::Kind::Fill(k.agent, k.on_agent)).small().show(ui);
                            if kit::tip(r, t("sh.give"), t("sh.give_tip"), &[], "").clicked() {
                                act = Some(self.share.give_back());
                            }
                            if *private {
                                kit::warn_badge(ui, t("sh.private_on"));
                            }
                        }
                        None if self.captured => {
                            kit::keycaps(ui, ESC_KEYS, fg);
                            ui.label(egui::RichText::new(t("tab.release")).size(12.0).color(fg));
                        }
                        None => {}
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let info = self.video.latest.info();
                    // con poco ancho (cajón ancho abierto) se recorta: nunca pisa la pestaña
                    if ui.available_width() > 60.0 {
                        let r = ui.add(egui::Label::new(egui::RichText::new(if info.is_empty() { self.video.desc.clone() } else { info }).size(11.0).color(k.dim)).truncate());
                        let _ = r;
                    }
                });
            }));
            let h = tab_resp.inner.response.rect.height();
            if (h - self.tab_h).abs() > 0.5 {
                self.tab_h = h;
                ctx.request_repaint();
            }
            // marco del vídeo: su color dice quién manda
            let avail = frame_rect;
            let resp = ui.interact(avail, ui.make_persistent_id("video-frame"), Sense::click_and_drag());
            let cr = egui::CornerRadius { nw: 0, ne: k.rl, sw: k.rl, se: k.rl };
            let frame_col = if tab.neutral && !k.hacker { k.line_strong } else { tab.color };
            ui.painter().rect_filled(avail, cr, k.video_bg);
            let inner = avail.shrink(2.0);
            if let Some(tex) = &self.tex {
                let (vw, vh) = (self.vsize.0.max(1) as f32, self.vsize.1.max(1) as f32);
                let s = (inner.width() / vw).min(inner.height() / vh);
                img_rect = Rect::from_center_size(inner.center(), Vec2::new(vw * s, vh * s));
                ui.painter().image(tex.id(), img_rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                // llega señal, pero lleva un rato en negro: que no parezca un cuelgue (#6)
                if self.black_since.is_some_and(|t| t.elapsed() >= BLACK_WARN) && !self.video.latest.stopped() {
                    let p = ui.painter();
                    let title = p.layout_no_wrap(t("vid.black").to_string(), theme::bold(14.0), k.on_warn_fill);
                    let body = p.layout(t("vid.black_d").to_string(), theme::regular(12.5), k.ink, 460.0f32.min(img_rect.width() - 48.0).max(120.0));
                    let bw = title.size().x.max(body.size().x) + 32.0;
                    let badge = Rect::from_center_size(Pos2::new(img_rect.center().x, img_rect.center().y - 10.0), Vec2::new(title.size().x + 20.0, 26.0));
                    let card = Rect::from_min_size(Pos2::new(img_rect.center().x - bw / 2.0, badge.max.y + 10.0), Vec2::new(bw, body.size().y + 20.0));
                    p.rect_filled(badge, egui::CornerRadius::same(k.rs), k.warn_fill);
                    p.galley(Pos2::new(badge.min.x + 10.0, badge.center().y - title.size().y / 2.0), title, k.on_warn_fill);
                    p.rect_filled(card, egui::CornerRadius::same(k.rs), k.raised);
                    p.galley(Pos2::new(card.min.x + 16.0, card.min.y + 10.0), body, k.ink);
                    ctx.request_repaint_after(Duration::from_millis(500));
                }
            } else {
                img_rect = inner;
                let msg = self.video.latest.error().map(|e| tf!("vid.none_err", e)).unwrap_or_else(|| t("vid.waiting").into());
                kit::center_text(ui.painter(), inner.center() - Vec2::new(0.0, 12.0), &msg, 18.0, k.dim);
                kit::center_text(ui.painter(), inner.center() + Vec2::new(0.0, 16.0), t("vid.blind"), 13.0, k.dim);
            }
            ui.painter().rect_stroke(avail, cr, egui::Stroke::new(2.0, frame_col), egui::StrokeKind::Inside);
            hov = resp.hovered();
            clicked = resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) && img_rect.contains(ui.input(|i| i.pointer.interact_pos()).unwrap_or(Pos2::ZERO));
            if !self.captured && hov && self.linked() {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            }
        });
        (img_rect, hov, clicked, act)
    }

    // ---- barra de estado: cadena de enlace · sd · LEDs · cifras · trabajo · avisos
    fn status_bar(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let k = theme::tk();
        egui::Panel::bottom("status")
            .exact_size(36.0)
            .frame(egui::Frame::new().fill(k.surface).inner_margin(egui::Margin::symmetric(16, 0)).stroke(egui::Stroke::new(1.0, k.line)))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    #[derive(Clone, Copy)]
                    enum St {
                        Ok,
                        Wait,
                        Off,
                    }
                    let link = match &self.link {
                        LinkState::Connected { .. } => St::Ok,
                        LinkState::Reconnecting { .. } | LinkState::Searching | LinkState::Connecting => St::Wait,
                    };
                    let (host, hid) = self.status.as_ref().map(|s| (s.0, s.1)).unwrap_or((false, false));
                    let usb = if !self.linked() { St::Off } else if host { St::Ok } else { St::Wait };
                    let hid_st = if !self.linked() || !host { St::Off } else if hid { St::Ok } else { St::Wait };
                    let hdmi = if self.tex.is_some() { St::Ok } else { St::Wait };
                    let ble_label = match &self.link {
                        LinkState::Connected { name, .. } => self.tools.dongle_name().unwrap_or(name).to_string(),
                        LinkState::Reconnecting { attempt, .. } => tf!("st.retry", attempt),
                        _ => self.opts.transport_desc.clone(),
                    };
                    let nodes = [("mac".to_string(), St::Ok), (ble_label, link), ("usb".into(), usb), ("hid".into(), hid_st), ("hdmi".into(), hdmi)];
                    let chain = ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for (n, (label, st)) in nodes.iter().enumerate() {
                            let (col, filled) = match st {
                                St::Ok => (k.ok, true),
                                St::Wait => (k.warn_fill, true),
                                St::Off => (k.off, false),
                            };
                            if n > 0 {
                                let (r, _) = ui.allocate_exact_size(Vec2::new(26.0, 12.0), Sense::hover());
                                let lc = if matches!(st, St::Ok) { k.ok_line } else { k.off };
                                ui.painter().hline(r.x_range().shrink(5.0), r.center().y, egui::Stroke::new(1.0, lc));
                            }
                            let (r, _) = ui.allocate_exact_size(Vec2::new(14.0, 12.0), Sense::hover());
                            kit::dot(ui.painter(), r.center(), col, filled);
                            ui.label(egui::RichText::new(label).size(12.0).color(if matches!(st, St::Off) { k.dim } else { k.ink }));
                        }
                    });
                    kit::tip(chain.response, t("st.chain_t"), t("st.chain_d"), &[], "");
                    ui.add_space(10.0);
                    if let Some((_, _, leds, sd, mode, boot)) = &self.status {
                        // la SD solo es un fallo en los modos que la usan (A Cargo, C Full); en Boarding o sin modo, «no aplica»
                        // la SD con su punto, como los nodos de la cadena
                        let (sd_label, sd_ink, sd_dot, sd_fill) = if *sd {
                            ("sd".to_string(), k.ink, k.ok, true)
                        } else if matches!(mode.as_deref(), Some("A") | Some("C")) {
                            (t("st.sd_none").into(), k.err, k.err, true)
                        } else {
                            ("sd".into(), k.dim, k.off, false)
                        };
                        let (r, _) = ui.allocate_exact_size(Vec2::new(10.0, 12.0), Sense::hover());
                        kit::dot(ui.painter(), r.center(), sd_dot, sd_fill);
                        ui.label(egui::RichText::new(sd_label).size(12.0).color(sd_ink)).on_hover_text(t("st.sd_tip"));
                        if *boot {
                            kit::warn_badge(ui, t("bar.bios"));
                        }
                        if self.insecure {
                            kit::warn_badge(ui, t("st.insecure")).on_hover_text(t("st.insecure_tip"));
                        }
                        ui.add_space(6.0);
                        // luces del teclado del servidor: encendida = rellena; apagada = solo el contorno, legible
                        let leds_r = ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            for (bit, n) in [(1u8, "Num"), (2, "Caps"), (4, "Scroll")] {
                                let on = leds & bit != 0;
                                let w = kit::keys_width(ui, &[n], 11.0);
                                let (r, _) = ui.allocate_exact_size(Vec2::new(w, 18.0), Sense::hover());
                                kit::paint_keys(ui.painter(), r.left_center(), &[n], 11.0, if on { k.led_on } else { k.dim }, if on { Some(theme::tint(k.led_on)) } else { None });
                            }
                        });
                        leds_r.response.on_hover_text(t("st.leds_tip"));
                    }
                    ui.add_space(10.0);
                    // el tiempo de ida y vuelta del enlace, con nombre (antes un «0 ms» suelto)
                    let rtt = self.rtt_us.map(|r| format!(" · {}", tf!("bar.ping", (r as f64 / 1000.0).max(1.0).round()))).unwrap_or_default();
                    let errs = ERRORS.load(Relaxed);
                    // el detalle (con las latencias: ordenar 4096 muestras bajo el cerrojo del BLE) solo al pasar por encima
                    let r = ui.label(egui::RichText::new(format!("{}p · {:.0} fps{rtt}", self.vsize.1, self.fps)).size(12.0).color(k.dim));
                    if r.hovered() {
                        let ws = riotkvm_core::latency::snapshot();
                        let mut det = tf!(
                            "bar.stats",
                            self.vsize.0, self.vsize.1, format!("{:.1}", self.age_ms), format!("{:.1}", self.age_end_ms), format!("{:.1}", self.dec_ms),
                            self.video.latest.dropped.load(std::sync::atomic::Ordering::Relaxed),
                            KEYS.load(Relaxed), BUTTONS.load(Relaxed), MOVES.load(Relaxed), errs, if self.hook_ok { "ok" } else { "NO" }, dlog::HOOK_SEEN.load(Relaxed)
                        );
                        if let Some(r) = self.rtt_us {
                            det.push_str(&format!("\nRTT {:.1} ms", r as f64 / 1000.0));
                        }
                        if ws.writes > 0 {
                            det.push_str(&format!("\n{} p50 {:.1} p99 {:.1} ms (n {}) · write {:.2} ms", t("bar.ev_write"), ws.ev_p50_ms, ws.ev_p99_ms, ws.ev_n, ws.write_avg_ms));
                        }
                        r.on_hover_text(det);
                    }
                    if errs > 0 {
                        ui.label(egui::RichText::new(format!("err {errs}")).size(12.0).color(k.err));
                    }
                    if let Some((label, done, total)) = self.job.clone() {
                        ui.add_space(10.0);
                        if total > 0 {
                            ui.add(egui::ProgressBar::new(done as f32 / total as f32).desired_width(90.0).desired_height(6.0));
                            ui.label(egui::RichText::new(format!("{label} {done}/{total}")).size(12.0));
                        } else {
                            ui.spinner();
                            ui.label(egui::RichText::new(label).size(12.0));
                        }
                        if kit::Btn::new(t("bar.cancel_esc")).small().show(ui).clicked() {
                            *action = Some(Action::StopJob);
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some((m, at)) = &self.dev_err {
                            if at.elapsed() < DEV_ERR_FOR {
                                ui.label(egui::RichText::new(m.as_str()).size(12.0).color(k.err));
                                return;
                            }
                        }
                        if let Some((m, at, err)) = &self.note {
                            if at.elapsed() < NOTE_FOR {
                                let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                ui.label(egui::RichText::new(m.as_str()).size(12.0).color(if *err { k.ink } else { k.ok }));
                                kit::dot(ui.painter(), r.center(), if *err { k.warn_fill } else { k.ok }, true);
                            }
                        }
                    });
                });
            });
    }

    /// Aplica un cambio de Ajustes (también los que se hacen desde la barra, como el sistema del servidor).
    fn apply_settings_change(&mut self, ctx: &egui::Context, ch: crate::settings::Change) {
        match ch {
            crate::settings::Change::Layout(n) => self.set_layout(n),
            crate::settings::Change::Opts(o, msg) => {
                self.send(Cmd::SetOpts(o));
                self.note(msg, false);
            }
            crate::settings::Change::Led(l) => self.send(Cmd::SetLed(l)),
            crate::settings::Change::Lang => ctx.send_viewport_cmd(egui::ViewportCommand::Title(t("app.title").into())),
            crate::settings::Change::Mouse(p) => self.set_mouse_pref(ctx, p),
        }
    }

    // ---- cajón lateral
    fn drawer_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, d: Drawer, action: &mut Option<Action>) {
        let k = theme::tk();
        let title = match d {
            Drawer::Video => t("vid.menu"),
            Drawer::Paste => t("pw.title"),
            Drawer::Settings => t("top.settings"),
            Drawer::Tools => t("top.tools"),
            Drawer::Terminal => t("top.term"),
        };
        let mut close = false;
        // se ensancha arrastrando el borde izquierdo (el terminal recuerda su ancho)
        let term = d == Drawer::Terminal;
        // Ajustes lleva su lista de secciones a la izquierda: más ancho por defecto y su propio tamaño guardado
        let set = d == Drawer::Settings;
        let pid = if term { "drawer-term" } else if set { "drawer-settings" } else { "drawer" };
        let max_w = (ctx.content_rect().width() - 360.0).max(380.0);
        let panel = egui::Panel::right(pid)
            .resizable(true)
            .default_size(if term { self.termp.width } else if set { 500.0_f32.min(max_w) } else { 400.0 })
            .size_range(if term { 360.0..=max_w } else if set { 440.0_f32.min(max_w)..=max_w.min(760.0) } else { 340.0..=max_w.min(720.0) });
        let shown = panel
            .frame(egui::Frame::new().fill(k.surface).inner_margin(if term { egui::Margin { left: 10, right: 8, top: 8, bottom: 6 } } else { egui::Margin { left: 18, right: 14, top: 12, bottom: 12 } }).stroke(egui::Stroke::new(1.0, if k.hacker { k.accent } else { k.line })))
            .show(ui, |ui| {
                let mut to_settings = false;
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(theme::case(title)).font(theme::bold(15.0)).color(k.ink));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if kit::Btn::ghost("", false).icon(Icon::Close).show(ui).on_hover_text(t("w.close")).clicked() {
                            close = true;
                        }
                        // el terminal lleva sus controles en esta fila: el resto del cajón es para él
                        if term {
                            to_settings = self.termp.header(ui);
                        }
                    });
                });
                if to_settings {
                    self.settings.show_terminal();
                    self.drawer = Some(Drawer::Settings);
                }
                if term {
                    ui.add_space(6.0);
                } else {
                    ui.add_space(4.0);
                    ui.painter().hline(ui.max_rect().x_range(), ui.cursor().min.y, egui::Stroke::new(1.0, k.line));
                    ui.add_space(10.0);
                }
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                match d {
                    Drawer::Terminal => {
                        let want = self.termp.body(ui, !self.captured, self.share.enabled());
                        if want && self.captured {
                            self.set_capture_why(ctx, false, "clic en el terminal");
                        }
                    }
                    Drawer::Video => self.video_body(ui),
                    Drawer::Paste => self.paste_body(ui, action),
                    Drawer::Settings => {
                        let info = crate::settings::Info { layout: &self.layout, mouse_abs: self.mode == MouseMode::Absolute, mouse_pref: self.mouse_pref, paste_chord: self.opts.paste_chord.label(), transport: &self.opts.transport_desc };
                        if let Some(ch) = self.settings.body(ui, ctx, &info, &mut self.termp, &mut self.share, &mut self.upd, self.fw) {
                            self.apply_settings_change(ctx, ch);
                        }
                        if std::mem::take(&mut self.settings.want_terminal) {
                            self.drawer = Some(Drawer::Terminal);
                        }
                    }
                    Drawer::Tools => {
                        self.tools.body(ui, ctx);
                        if let Some(n) = self.tools.take_rename() {
                            self.send(Cmd::SetName(n));
                        }
                        for c in self.tools.take_cmds() {
                            self.send(c);
                        }
                    }
                }
            });
        grip(ui.painter(), shown.response.rect, k.line_strong);
        if term {
            let dragging = ctx.input(|i| i.pointer.primary_down());
            self.termp.set_width(shown.response.rect.width(), dragging);
        }
        // Esc es del terminal mientras tiene el foco (vim, Claude Code...): no cierra el cajón
        if close || ctx.input(|i| i.key_pressed(Key::Escape)) && !self.captured && !self.palette && self.job.is_none() && !(term && self.termp.focused) {
            if !(d == Drawer::Tools && self.tools.busy()) {
                self.drawer = None;
            }
        }
    }

    fn video_body(&mut self, ui: &mut egui::Ui) {
        let k = theme::tk();
        kit::section(ui, t("vid.source"));
        let mut pick_src: Option<String> = None;
        let auto = self.src_pref == "auto" || self.src_pref.is_empty();
        if kit::option_card(ui, auto, k.accent, t("vid.auto"), "", |ui| {
            icons::show(ui, Icon::Video, 18.0, if auto { k.accent } else { k.dim });
        })
        .clicked()
        {
            pick_src = Some("auto".into());
        }
        for d in self.devices.clone() {
            let on = self.src_pref.eq_ignore_ascii_case(&d.name);
            let desc = format!("{}{}{}", if d.node.is_empty() { String::new() } else { format!("[{}]", d.node) }, if d.capture_card { t("vid.card") } else { "" }, if d.virtual_cam { " (virtual)" } else { "" });
            if kit::option_card(ui, on, k.accent, &d.name, desc.trim(), |ui| {
                icons::show(ui, Icon::Video, 18.0, if on { k.accent } else { k.dim });
            })
            .clicked()
            {
                pick_src = Some(d.name.clone());
            }
        }
        let none = self.src_pref == "none";
        if kit::option_card(ui, none, k.accent, t("vid.none"), "", |ui| {
            icons::show(ui, Icon::Close, 18.0, if none { k.accent } else { k.dim });
        })
        .clicked()
        {
            pick_src = Some("none".into());
        }
        let r = kit::Btn::new(t("vid.refresh")).small().show(ui);
        if kit::tip(r, t("vid.refresh"), t("vid.refresh_tip"), &[], "").clicked() {
            self.refresh_devices();
            if self.video.latest.error().map(|e| e.contains("se detienen los reintentos")).unwrap_or(false) {
                let p = if self.src_pref.is_empty() { "auto".to_string() } else { self.src_pref.clone() };
                self.select_source(&p);
            }
        }
        ui.add_space(8.0);
        kit::section(ui, t("vid.res"));
        let avail: Vec<(String, u32, u32, u32)> = if self.modes.is_empty() {
            VIDEO_MODES.iter().map(|m| (t_or(m.0).to_string(), m.1, m.2, m.3)).collect()
        } else {
            self.modes.iter().map(|(w, h, f)| (format!("{w}x{h} · {f} fps{}", if (*w, *h, *f) == (1280, 720, 60) { t("vid.low_lat") } else { "" }), *w, *h, *f)).collect()
        };
        let mut pick: Option<(u32, u32, u32)> = None;
        for (label, w, h, fps) in &avail {
            let on = (*w, *h, *fps) == (self.video.mode.w, self.video.mode.h, self.video.mode.fps);
            if kit::option_card(ui, on, k.accent, label, "", |_| {}).clicked() && !on {
                pick = Some((*w, *h, *fps));
            }
        }
        if let Some(p) = pick_src {
            self.select_source(&p);
        }
        if let Some((w, h, fps)) = pick {
            save_video_mode(w, h, fps);
            let mode = Mode { w, h, fps, format: "mjpeg".into() };
            self.video.restart(mode);
            self.tex = None;
            self.vsize = (0, 0);
        }
    }

    fn paste_body(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let k = theme::tk();
        let chord = self.opts.paste_chord.label();
        let chord_keys: Vec<&str> = chord.split('+').collect();
        let r = kit::Btn::primary(tf!("paste.clip", chord)).icon(Icon::Paste).show(ui);
        if kit::tip(r, t("paste.clip_t"), t("tip.paste"), &chord_keys, "").clicked() {
            *action = Some(Action::PasteClip);
        }
        ui.add_space(6.0);
        kit::section(ui, t("pw.text"));
        ui.label(egui::RichText::new(tf!("pw.layout", if self.paste.physical { t("pw.us_physical") } else { self.layout.as_str() }, if self.paste.physical { "BIOS" } else { t("pw.server") })).size(12.0).color(k.dim));
        ui.add_sized([ui.available_width(), 160.0], egui::TextEdit::multiline(&mut self.paste_text).font(egui::TextStyle::Monospace).hint_text(t("pw.hint")).desired_rows(8));
        ui.horizontal(|ui| {
            if kit::Btn::primary(t("pw.type")).show(ui).clicked() {
                *action = Some(Action::PasteText);
            }
            if kit::Btn::new(t("pw.clear")).show(ui).clicked() {
                self.paste_text.clear();
            }
            ui.label(egui::RichText::new(tf!("pw.chars", self.paste_text.chars().count())).size(12.0).color(k.dim));
        });
        ui.add_space(8.0);
        kit::section(ui, t("pw.how"));
        // las dos formas como tarjetas, igual que el resto de cajones
        for (phys, title, desc) in [(false, t("pw.by_layout_t"), t("pw.by_layout_d")), (true, t("pw.physical_t"), t("pw.physical_d"))] {
            let on = self.paste.physical == phys;
            if kit::option_card(ui, on, k.accent, title, desc, |ui| {
                icons::show(ui, if phys { Icon::Keys } else { Icon::Paste }, 18.0, if on { k.accent } else { k.dim });
            })
            .clicked()
            {
                self.paste.physical = phys;
            }
        }
        ui.add_space(8.0);
        // la velocidad con un solo control: el deslizador, con su valor escrito al lado
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut self.paste.per_key_ms, 0..=50).show_value(false));
            ui.label(egui::RichText::new(tf!("pw.per_key", self.paste.per_key_ms)).color(k.ink));
        });
        ui.checkbox(&mut self.paste.confirm_always, tf!("paste.confirm", CONFIRM_OVER));
    }

    // ---- paleta «Enviar teclas»: escribir una combinación o elegirla; repetir para pillar el arranque
    fn keys_palette(&mut self, ctx: &egui::Context, action: &mut Option<Action>) {
        let k = theme::tk();
        let q = self.pal_q.trim().to_lowercase();
        let list: Vec<(&str, &str, &str)> = [(t("keys.system"), KEYS_SYSTEM), ("Linux TTY", KEYS_TTY), (t("keys.fn"), KEYS_BIOS)]
            .iter()
            .flat_map(|(g, l)| l.iter().map(move |(label, combo)| (*g, *label, *combo)))
            .filter(|(_, label, combo)| q.is_empty() || combo.contains(&q) || t_or(label).to_lowercase().contains(&q))
            .collect();
        let mut close = false;
        let area = egui::Area::new(egui::Id::unique("keys-palette")).order(egui::Order::Foreground).anchor(egui::Align2::CENTER_TOP, Vec2::new(0.0, 112.0)).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).fill(k.raised).corner_radius(egui::CornerRadius::same(k.rl)).inner_margin(egui::Margin::same(0)).show(ui, |ui| {
                ui.set_width(620.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(">").font(theme::mono(16.0)).color(k.accent));
                        let r = ui.add(egui::TextEdit::singleline(&mut self.pal_q).hint_text(t("pal.hint")).frame(egui::Frame::NONE).font(theme::regular(15.0)).desired_width(470.0));
                        if !r.has_focus() && !r.lost_focus() {
                            r.request_focus();
                        }
                        ui.label(egui::RichText::new(t("pal.keys")).size(11.0).color(k.dim));
                        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            let combo = list.first().filter(|_| !q.is_empty()).map(|(_, _, c)| c.to_string()).unwrap_or_else(|| self.pal_q.trim().to_string());
                            if !combo.is_empty() {
                                *action = Some(Action::Keys(combo));
                            }
                            close = true;
                        }
                    });
                });
                ui.separator();
                egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                    ui.add_space(4.0);
                    // agrupada por secciones con su encabezado (antes cada fila repetía «Sistema» a la derecha)
                    let mut last_g = "";
                    for (g, label, combo) in &list {
                        if *g != last_g {
                            last_g = g;
                            let (hr, _) = ui.allocate_exact_size(Vec2::new(620.0, 28.0), Sense::hover());
                            ui.painter().text(Pos2::new(hr.min.x + 16.0, hr.max.y - 7.0), egui::Align2::LEFT_BOTTOM, theme::case(g), theme::bold(11.0), k.dim);
                        }
                        let shown = t_or(label);
                        let keys: Vec<&str> = shown.split(['+', '/']).map(str::trim).filter(|s| !s.is_empty()).collect();
                        let (r, resp) = ui.allocate_exact_size(Vec2::new(620.0, 34.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(r.shrink2(Vec2::new(6.0, 1.0)), egui::CornerRadius::same(k.rs), k.hov);
                        }
                        kit::paint_keys(ui.painter(), Pos2::new(r.min.x + 16.0, r.center().y), &keys, 12.0, k.ink, if k.hacker { None } else { Some(k.key_bg) });
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            *action = Some(Action::Keys(combo.to_string()));
                            close = true;
                        }
                    }
                    if list.is_empty() {
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(tf!("pal.raw", self.pal_q.trim())).color(k.dim));
                        ui.add_space(8.0);
                    }
                });
                ui.separator();
                egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 8)).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(t("pal.repeat")).size(12.0).color(k.dim));
                        ui.add(egui::TextEdit::singleline(&mut self.rep_combo).desired_width(60.0));
                        ui.add(egui::DragValue::new(&mut self.rep_interval).range(20..=2000).suffix(" ms"));
                        ui.add(egui::DragValue::new(&mut self.rep_secs).range(1.0..=120.0).suffix(" s"));
                        if self.job.is_some() {
                            if kit::Btn::danger(t("keys.stop")).small().show(ui).clicked() {
                                *action = Some(Action::StopJob);
                            }
                        } else {
                            let r = kit::Btn::new(t("keys.start_repeat")).small().show(ui);
                            if kit::tip(r, t("keys.start_repeat"), t("tip.repeat"), &[], "").clicked() {
                                *action = Some(Action::Repeat);
                                close = true;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(t("tip.repeat")).size(11.5).color(k.dim));
                });
            });
        });
        let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().map(|p| !area.response.rect.contains(p)).unwrap_or(false));
        if close || ctx.input(|i| i.key_pressed(Key::Escape)) || (outside && !area.response.hovered()) {
            self.palette = false;
            self.pal_q.clear();
        }
    }

    // ---- confirmación de pegados largos
    /// Confirmación del cambio de modo del dongle: dice qué pierde el servidor mientras se reinicia.
    fn confirm_mode(&mut self, ctx: &egui::Context) {
        let Some(m) = self.mode_ask else { return };
        let k = theme::tk();
        let (_, col) = theme::mode_style(Some(&m.to_string()));
        let title = match m {
            'A' => t("md.a_t"),
            'B' => t("md.b_t"),
            _ => t("md.c_t"),
        };
        let mut close = false;
        egui::Window::new(t("md.ask_title")).id(egui::Id::unique("confirm-mode")).title_bar(false).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                kit::dot(ui.painter(), r.center(), col, true);
                ui.label(egui::RichText::new(tf!("md.ask", title)).font(theme::bold(15.0)).color(k.ink));
            });
            ui.add_space(6.0);
            let loses = match m {
                'A' => t("md.lose_hid"),
                'B' => t("md.lose_sd"),
                _ => t("md.lose_none"),
            };
            ui.label(egui::RichText::new(loses).color(k.dim));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if kit::Btn::primary(tf!("md.do", title)).show(ui).clicked() {
                    self.send(Cmd::SetMode(m));
                    self.note(tf!("md.sent", title), false);
                    close = true;
                }
                if kit::Btn::new(t("w.cancel")).show(ui).clicked() {
                    close = true;
                }
            });
        });
        if close || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.mode_ask = None;
        }
    }

    fn confirm_paste(&mut self, ctx: &egui::Context, action: &mut Option<Action>) {
        let Some(p) = &self.pending else { return };
        let k = theme::tk();
        let n = p.text.chars().count();
        let lines = p.text.lines().count();
        let est = n as f32 * self.paste.per_key_ms as f32 / 1000.0;
        let preview: String = p.text.chars().take(200).collect();
        let mut bads: Vec<char> = Vec::new();
        for c in &p.bad {
            if !bads.contains(c) && bads.len() < 8 {
                bads.push(*c);
            }
        }
        egui::Window::new(t("cp.title")).id(egui::Id::unique("confirm-paste")).title_bar(false).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(egui::RichText::new(t("cp.title")).font(theme::bold(16.0)));
            ui.label(egui::RichText::new(tf!("cp.summary", n, lines, p.layout, format!("{est:.0}"))).color(k.dim));
            if !p.bad.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    kit::warn_badge(ui, t("cp.badge"));
                    ui.label(tf!("cp.bad", p.bad.len(), bads.iter().map(|c| if c.is_control() { format!("U+{:04X}", *c as u32) } else { c.to_string() }).collect::<Vec<_>>().join(" ")));
                });
            }
            egui::Frame::new().fill(k.card).corner_radius(egui::CornerRadius::same(k.r)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(egui::RichText::new(preview).monospace().color(k.dim)).wrap());
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if kit::Btn::primary(t("cp.type")).show(ui).clicked() {
                    *action = Some(Action::ConfirmPaste);
                }
                if kit::Btn::new(t("w.cancel")).show(ui).clicked() {
                    *action = Some(Action::CancelPending);
                }
            });
        });
    }
}

