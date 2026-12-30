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

mod drawer;
mod input;
mod prefs;
mod statusbar;
mod topbar;
mod video_view;

use topbar::{ESC_KEYS, STOP_KEYS};
pub use prefs::{load_video_mode, MousePref, VIDEO_MODES};
use prefs::{save_video_mode, PasteCfg, CONFIRM_OVER};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MouseMode {
    Absolute,
    Relative,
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

/// Sin cuadros nuevos durante este tiempo, la capturadora se da por colgada y se reabre.
const VIDEO_STALL: Duration = Duration::from_secs(3);
/// Cuánto se ve un aviso en la barra de estado.
const NOTE_FOR: Duration = Duration::from_secs(25);
/// Cuánto se ve un error del dongle en la barra de estado.
const DEV_ERR_FOR: Duration = Duration::from_secs(6);
/// Sin vídeo, cada cuánto se vuelven a enumerar las capturadoras por si aparece una.
const DEV_RESCAN: Duration = Duration::from_secs(4);
/// Repintado de fondo sin nada que esperar: lo que cambia por sí solo (enlace, vídeo, agentes, terminal) ya despierta
/// la ventana; esto solo recoge lo que se escape.
const IDLE_TICK: Duration = Duration::from_secs(1);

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
    /// Con captura: los eventos del fotograma, apartados ANTES de que egui los vea (Tab, Espacio, Intro, flechas no mueven
    /// el foco ni pulsan botones de la ventana: todo el teclado es del servidor).
    cap_events: Vec<egui::Event>,
    hook_ok: bool,
    /// Última comprobación del permiso de Accesibilidad (macOS: el hook se instala al concederlo, sin reiniciar).
    hook_poll: Instant,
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
    /// Último reinicio de la capturadora por quedarse sin cuadros (vigilante de `poll_video_source`).
    video_kick: Instant,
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
            cap_events: Vec::new(),
            hook_ok,
            hook_poll: Instant::now(),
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
            video_kick: Instant::now(),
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
        // vigilante: una capturadora que deja de dar cuadros (otro programa la abrió, el driver se colgó) se reabre sola.
        // Cada 5 s como mucho, para no pelearse con quien la tenga
        if !matches!(self.video.source, Source::None | Source::Pattern) && self.switching.is_none() {
            let stalled = self.last_arrived.is_some_and(|t| t.elapsed() > VIDEO_STALL);
            if stalled && self.video_kick.elapsed() > VIDEO_STALL + Duration::from_secs(2) {
                dlog!("vídeo sin cuadros {:.1} s: se reabre la capturadora", self.last_arrived.map(|t| t.elapsed().as_secs_f32()).unwrap_or(0.0));
                self.video_kick = Instant::now();
                let m = self.video.mode.clone();
                self.video.restart(m);
            }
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

    /// macOS sin permiso de Accesibilidad: cada 2 s mira si ya se ha concedido y entonces instala el hook.
    fn retry_hook(&mut self, ctx: &egui::Context) {
        if !cfg!(target_os = "macos") || self.hook_ok || !self.opts.hook || self.hook_poll.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.hook_poll = Instant::now();
        if hook::permission_missing() {
            return;
        }
        let c = ctx.clone();
        self.hook_ok = hook::install(self.session.tx.clone(), move || c.request_repaint());
        dlog!("permiso de Accesibilidad concedido: hook={}", self.hook_ok);
        if self.hook_ok && self.captured {
            hook::set_captured(true);
        }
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

}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.cap_events.clear();
        if !self.captured || self.job.is_some() {
            return;
        }
        // el teclado entero va al servidor: egui no recibe teclas ni texto (ni navegación con Tab ni atajos propios)
        self.cap_events = raw.events.clone();
        raw.events.retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_)));
    }
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events();
        self.retry_hook(&ctx);
        self.poll_video_source();
        self.upload_video(&ctx);
        self.tools.tick(&ctx, self.drawer == Some(Drawer::Terminal));
        self.upd.tick(&ctx);
        // RIOTKVM_GUI_TEXTS (pruebas de textos): recarga el CSV al guardarlo
        if let Some(r) = crate::i18n::poll() {
            match r {
                Ok(m) => self.note(m, false),
                Err(e) => self.note(e, true),
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(t("app.title").into()));
            ctx.request_repaint();
        }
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
        if let Some(a) = self.top_bar(ui, &ctx) {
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
}

