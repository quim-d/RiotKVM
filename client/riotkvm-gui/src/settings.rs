//! Ventana de Ajustes (pestañas): equipo controlado (compatibilidad de los clics del ratón), teclado del servidor, luz
//! del dongle e información. No toca la sesión directamente: devuelve un `Change` y `App` lo aplica (`Cmd::SetOpts`,
//! `Cmd::SetLayout`, `Cmd::SetLed`).
//!
//! Idioma: el de la GUI (`i18n`), se aplica en caliente y se guarda en `lang.txt`.
//!
//! Luz: el ajuste vive en el dongle (NVS, firmware 1.2.0+). La pestaña muestra el que el dongle reporta al conectar
//! (`Event::Led`); sin enlace, el último conocido (`led.txt`). Se aplica en caliente al tocarla.
//!
//! Compatibilidad con el SO destino (comprobado con hardware): Fedora no reacciona a los botones del informe ABSOLUTO;
//! el macOS destino solo reacciona a ellos; Windows funciona con los botones por el ratón relativo (el defecto).
//! Se guarda en `target.txt` (directorio de estado de `riotkvm_core::config`); `RIOTKVM_ABS_BUTTONS` manda al arrancar.

use crate::i18n::{self, t, Lang};
use crate::icons::{self, Icon};
use crate::{dlog, hook, kit, theme, tf};
use riotkvm_core::led::{Led, DEFAULT_BRIGHT};
use riotkvm_core::session::{abs_buttons_env_override, SessionOpts, TargetOs};
use eframe::egui;

const FILE: &str = "target.txt";

/// Compatibilidad con el equipo controlado: un SO (preajuste) o manual (`os: None`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Compat {
    pub os: Option<TargetOs>,
    /// Clics y rueda del ratón absoluto por el ratón relativo (true) o por el informe absoluto (false).
    pub via_rel: bool,
}

impl Default for Compat {
    fn default() -> Self {
        Compat { os: Some(TargetOs::Windows), via_rel: TargetOs::Windows.abs_buttons_via_rel() }
    }
}

impl Compat {
    pub fn opts(&self) -> SessionOpts {
        SessionOpts { abs_buttons_via_rel: self.os.map(|o| o.abs_buttons_via_rel()).unwrap_or(self.via_rel) }
    }

    /// `os=macos|windows|x11|wayland|manual` (lee también los viejos linux/fedora) y `clicks=abs|rel` (solo cuenta en manual).
    pub fn from_text(t: &str) -> Compat {
        let mut c = Compat::default();
        let mut manual = false;
        for l in t.lines() {
            match l.split_once('=') {
                Some(("os", v)) if v.trim() == "manual" => manual = true,
                Some(("os", v)) => {
                    if let Some(o) = TargetOs::parse(v) {
                        c.os = Some(o);
                    }
                }
                Some(("clicks", v)) => c.via_rel = v.trim() != "abs",
                _ => {}
            }
        }
        if manual {
            c.os = None;
        } else if let Some(o) = c.os {
            c.via_rel = o.abs_buttons_via_rel();
        }
        c
    }

    pub fn to_text(&self) -> String {
        let via_rel = self.opts().abs_buttons_via_rel;
        format!("os={}\nclicks={}\n", self.os.map(|o| o.name()).unwrap_or("manual"), if via_rel { "rel" } else { "abs" })
    }

    fn load() -> Compat {
        riotkvm_core::config::load(FILE).map(|t| Compat::from_text(&t)).unwrap_or_default()
    }

    fn save(&self) {
        riotkvm_core::config::save(FILE, &self.to_text());
    }
}

/// Opciones con las que arranca la sesión: `RIOTKVM_ABS_BUTTONS` > lo guardado > Windows (clics por el relativo).
pub fn initial_session_opts() -> SessionOpts {
    match abs_buttons_env_override() {
        Some(v) => SessionOpts { abs_buttons_via_rel: v },
        None => Compat::load().opts(),
    }
}

fn path_label(via_rel: bool) -> &'static str {
    if via_rel {
        t("n.via_rel")
    } else {
        t("n.via_abs")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Target,
    Look,
    Keyboard,
    Light,
    Lang,
    Terminal,
    Agents,
    Info,
}

/// Muestras rápidas de color: la paleta de docs/DESIGN.md (nombre = clave de `i18n`).
const SWATCHES: [(egui::Color32, &str); 8] = [
    (egui::Color32::from_rgb(0x00, 0xFF, 0x00), "c.green"),
    (egui::Color32::from_rgb(0xFF, 0x00, 0x00), "c.red"),
    (egui::Color32::from_rgb(0xFF, 0x80, 0x00), "c.orange"),
    (egui::Color32::from_rgb(0x00, 0x00, 0xFF), "c.blue"),
    (egui::Color32::from_rgb(0x00, 0xC8, 0xFF), "c.cyan"),
    (egui::Color32::from_rgb(0x80, 0x00, 0xFF), "c.purple"),
    (egui::Color32::from_rgb(0xFF, 0xFF, 0x00), "c.yellow"),
    (egui::Color32::from_rgb(0xFF, 0xFF, 0xFF), "c.white"),
];

/// Estado de la pestaña Luz.
struct Light {
    /// Ajuste mostrado (el del dongle si se conoce).
    led: Led,
    /// Color y brillo para "Color" aunque ahora esté en auto/apagado.
    rgb: [u8; 3],
    bright: u8,
    /// `Some(false)` = el firmware conectado no admite control de la luz.
    supported: Option<bool>,
}

impl Light {
    fn new(led: Led) -> Light {
        let mut l = Light { led, rgb: [0x00, 0xFF, 0x00], bright: DEFAULT_BRIGHT, supported: None };
        l.remember(led);
        l
    }

    fn remember(&mut self, led: Led) {
        self.led = led;
        if let Led::Color { rgb, bright } = led {
            self.rgb = rgb;
            self.bright = bright;
        }
    }
}

/// Lo que la ventana necesita saber de la app para pintarse.
pub struct Info<'a> {
    pub layout: &'a str,
    pub mouse_abs: bool,
    pub mouse_pref: crate::app::MousePref,
    pub paste_chord: &'a str,
    pub transport: &'a str,
    /// macOS: el hook no está por falta del permiso de Accesibilidad (aviso con botón en Teclado).
    pub ax_missing: bool,
}

/// Cambio pedido desde la ventana; lo aplica `App`.
pub enum Change {
    Layout(&'static str),
    /// Opciones nuevas de la sesión + texto para la barra de estado.
    Opts(SessionOpts, String),
    /// Luz del dongle.
    Led(Led),
    /// Idioma de la GUI (ya aplicado): la app actualiza el título de la ventana.
    Lang,
    /// Modo del ratón elegido (auto / abs / rel).
    Mouse(crate::app::MousePref),
}

pub struct Settings {
    /// Se ha pedido abrir el terminal (conectar un agente desde Ajustes › Agentes); la ventana lo consume.
    pub want_terminal: bool,
    pub open: bool,
    tab: Tab,
    compat: Compat,
    /// `RIOTKVM_ABS_BUTTONS` fijó el arranque (se muestra el aviso hasta que se elija otra cosa aquí).
    env_note: Option<bool>,
    light: Light,
}

impl Settings {
    pub fn new() -> Settings {
        let mut compat = Compat::load();
        let env = abs_buttons_env_override();
        if let Some(v) = env {
            if v != compat.opts().abs_buttons_via_rel {
                compat = Compat { os: None, via_rel: v }; // se muestra lo que de verdad está en uso (no se guarda)
            }
        }
        // (pruebas/capturas) RIOTKVM_GUI_SETTINGS=target|keyboard|light|lang|info abre la ventana en esa pestaña
        let tab = match riotkvm_core::config::env("GUI_SETTINGS").as_deref() {
            Some("keyboard") => Some(Tab::Keyboard),
            Some("look") => Some(Tab::Look),
            Some("light") => Some(Tab::Light),
            Some("lang") => Some(Tab::Lang),
            Some("info") => Some(Tab::Info),
            Some("terminal") => Some(Tab::Terminal),
            Some("agents") | Some("agent") => Some(Tab::Agents),
            Some(_) => Some(Tab::Target),
            None => None,
        };
        Settings { open: tab.is_some(), tab: tab.unwrap_or(Tab::Target), compat, env_note: env, want_terminal: false, light: Light::new(Led::load_saved().unwrap_or(Led::Auto)) }
    }

    /// Luz reportada por la sesión (`Event::Led`): el estado real del dongle, o `None` si su firmware no la admite.
    pub fn on_led(&mut self, led: Option<Led>) {
        match led {
            Some(l) => {
                self.light.supported = Some(true);
                if l != self.light.led {
                    l.save();
                }
                self.light.remember(l);
            }
            None => self.light.supported = Some(false),
        }
    }

    /// Contenido del cajón «Ajustes».
    /// Abre Ajustes en la pestaña del terminal (botón de ajustes del cajón Terminal).
    pub fn show_terminal(&mut self) {
        self.tab = Tab::Terminal;
    }

    /// Abre Ajustes en Agentes.
    pub fn show_agents(&mut self) {
        self.tab = Tab::Agents;
    }

    /// Abre Ajustes en Info (aviso de versión nueva).
    pub fn show_info(&mut self) {
        self.tab = Tab::Info;
    }

    pub fn body(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, info: &Info, term: &mut crate::termpanel::TermPanel, share: &mut crate::share::Share, upd: &mut crate::updates::Updates, fw: Option<riotkvm_core::FwVersion>) -> Option<Change> {
        // dos columnas: las secciones a la izquierda (caben las 7 sin partirse) y su contenido a la derecha
        const TABS: [(Tab, Icon, &str); 8] = [
            (Tab::Target, Icon::Server, "s.tab_target"),
            (Tab::Look, Icon::Look, "s.tab_look"),
            (Tab::Keyboard, Icon::Keys, "s.tab_keyboard"),
            (Tab::Light, Icon::Light, "s.tab_light"),
            (Tab::Lang, Icon::Lang, "s.tab_lang"),
            (Tab::Terminal, Icon::Terminal, "s.tab_term"),
            (Tab::Agents, Icon::Agent, "s.tab_agents"),
            (Tab::Info, Icon::Info, "s.tab_info"),
        ];
        let k = theme::tk();
        let items: Vec<(Icon, &str)> = TABS.iter().map(|&(_, i, key)| (i, t(key))).collect();
        let sel = TABS.iter().position(|&(tab, ..)| tab == self.tab).unwrap_or(0);
        let mut out = None;
        ui.horizontal_top(|ui| {
            let nav_w = 124.0;
            if let Some(i) = kit::nav(ui, &items, sel, nav_w) {
                self.tab = TABS[i].0;
            }
            let x = ui.cursor().min.x + 6.0;
            ui.painter().vline(x, ui.max_rect().y_range(), egui::Stroke::new(1.0, k.line));
            ui.add_space(14.0);
            ui.vertical(|ui| {
                out = egui::ScrollArea::vertical().id_salt("settings-body").auto_shrink([false, false]).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded).show(ui, |ui| match self.tab {
                    Tab::Target => self.target_tab(ui, info),
                    Tab::Look => look_tab(ui, ctx),
                    Tab::Keyboard => keyboard_tab(ui, info),
                    Tab::Light => self.light_tab(ui),
                    Tab::Lang => lang_tab(ui),
                    Tab::Terminal => {
                        term.settings_ui(ui);
                        None
                    }
                    Tab::Agents => {
                        self.want_terminal |= share.settings_ui(ui, term);
                        None
                    }
                    Tab::Info => {
                        upd.ui(ui, fw);
                        ui.add_space(6.0);
                        info_tab(ui, info);
                        None
                    }
                })
                .inner;
            });
        });
        out
    }

    fn target_tab(&mut self, ui: &mut egui::Ui, info: &Info) -> Option<Change> {
        use crate::app::MousePref;
        let k = theme::tk();
        kit::section(ui, t("s.mouse_title"));
        let mut mouse = None;
        for (p, icon, title, desc) in [
            (MousePref::Auto, None, t("m.auto_t"), t("m.auto_d")),
            (MousePref::Abs, Some(Icon::Abs), t("m.abs_t"), t("m.abs_d")),
            (MousePref::Rel, Some(Icon::Rel), t("m.rel_t"), t("m.rel_d")),
        ] {
            let on = info.mouse_pref == p;
            if kit::option_card(ui, on, k.accent, title, desc, |ui| {
                let c = if on { k.accent } else { k.dim };
                match icon {
                    Some(i) => {
                        icons::show(ui, i, 18.0, c);
                    }
                    None => {
                        icons::show(ui, Icon::Mouse, 18.0, c);
                    }
                }
            })
            .clicked()
                && !on
            {
                mouse = Some(Change::Mouse(p));
            }
        }
        if mouse.is_some() {
            return mouse;
        }
        ui.add_space(8.0);
        kit::section(ui, t("s.os_title"));
        let before = self.compat;
        // las mismas tarjetas que el ratón: logo, nombre y por dónde salen los clics
        for o in TargetOs::ALL {
            let on = self.compat.os == Some(o);
            let desc = t(os_desc(o));
            let fill = if on { theme::over(k.surface, theme::tint(k.accent)) } else { k.surface };
            if kit::option_card(ui, on, k.accent, o.label(), desc, |ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                icons::paint_os(ui, o, r, if on { k.accent } else { k.dim }, fill);
            })
            .clicked()
                && !on
            {
                self.compat = Compat { os: Some(o), via_rel: o.abs_buttons_via_rel() };
            }
        }
        ui.add_space(6.0);
        egui::CollapsingHeader::new(t("s.advanced")).id_salt("advanced").default_open(self.compat.os.is_none()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(t("s.clicks_via"));
                if ui.radio(!self.compat.via_rel, t("s.abs")).clicked() {
                    self.compat = Compat { os: None, via_rel: false };
                }
                if ui.radio(self.compat.via_rel, t("s.rel")).clicked() {
                    self.compat = Compat { os: None, via_rel: true };
                }
            });
        });
        if !info.mouse_abs {
            let msg = if self.compat.os == Some(TargetOs::Macos) { t("s.rel_macos") } else { t("s.rel_na") };
            ui.colored_label(theme::warn(), msg);
        } else if self.env_note.is_some() {
            ui.colored_label(theme::warn(), t("s.env_note"));
        }
        self.commit_compat(before)
    }

    /// Sistema elegido (None = a mano, en Avanzado).
    pub fn target_os(&self) -> Option<TargetOs> {
        self.compat.os
    }

    /// Elige el sistema del servidor desde fuera de Ajustes (barra superior).
    pub fn pick_os(&mut self, o: TargetOs) -> Option<Change> {
        let before = self.compat;
        self.compat = Compat { os: Some(o), via_rel: o.abs_buttons_via_rel() };
        self.commit_compat(before)
    }

    fn commit_compat(&mut self, before: Compat) -> Option<Change> {
        if self.compat == before {
            return None;
        }
        self.compat.save();
        self.env_note = None;
        let opts = self.compat.opts();
        let who = self.compat.os.map(|o| o.label()).unwrap_or(t("s.manual"));
        dlog!("compatibilidad destino -> {who}: abs_buttons_via_rel={}", opts.abs_buttons_via_rel);
        Some(Change::Opts(opts, tf!("n.target", who, path_label(opts.abs_buttons_via_rel))))
    }
}

impl Settings {
    fn light_tab(&mut self, ui: &mut egui::Ui) -> Option<Change> {
        let k = theme::tk();
        let l = &mut self.light;
        let before = l.led;
        // vista previa: el dongle con su luz tal como queda (color, brillo y halo)
        light_preview(ui, l.led);
        ui.add_space(8.0);
        let is_color = matches!(l.led, Led::Color { .. });
        let opts: [(bool, &str, &str, Led); 3] = [
            (l.led == Led::Auto, "s.auto", "s.auto_d", Led::Auto),
            (is_color, "s.color", "s.color_d", Led::Color { rgb: l.rgb, bright: l.bright }),
            (l.led == Led::Off, "s.off", "s.off_d", Led::Off),
        ];
        for (on, title, desc, led) in opts {
            if kit::option_card(ui, on, k.accent, t(title), t(desc), |ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                match led {
                    Led::Auto => {
                        // tres puntos: los colores de los modos
                        for (n, c) in tk_modes().into_iter().enumerate() {
                            ui.painter().circle_filled(r.center() + egui::vec2(-5.5 + 5.5 * n as f32, 0.0), 2.6, c);
                        }
                    }
                    Led::Off => {
                        ui.painter().circle_stroke(r.center(), 6.0, egui::Stroke::new(1.5, k.dim));
                    }
                    Led::Color { .. } => {
                        ui.painter().circle_filled(r.center(), 6.5, egui::Color32::from_rgb(l.rgb[0], l.rgb[1], l.rgb[2]));
                    }
                }
            })
            .clicked()
                && !on
            {
                l.led = led;
            }
        }
        // se decide DESPUÉS de las tarjetas: si se acaba de elegir Automática o Apagada, no se vuelve a Color
        if matches!(l.led, Led::Color { .. }) {
            ui.add_space(10.0);
            kit::section(ui, t("s.color_t"));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (c, name) in SWATCHES {
                    let on = l.rgb == [c.r(), c.g(), c.b()];
                    let (r, resp) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
                    let p = ui.painter();
                    p.circle_filled(r.center(), 10.0, c);
                    p.circle_stroke(r.center(), 10.0, egui::Stroke::new(1.0, k.line));
                    if on {
                        p.circle_stroke(r.center(), 12.5, egui::Stroke::new(2.0, k.accent));
                    } else if resp.hovered() {
                        p.circle_stroke(r.center(), 12.5, egui::Stroke::new(1.0, k.line_strong));
                    }
                    if resp.on_hover_text(t(name)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        l.rgb = [c.r(), c.g(), c.b()];
                    }
                }
                // «+»: cualquier otro color
                let (r, resp) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
                let custom = !SWATCHES.iter().any(|(c, _)| l.rgb == [c.r(), c.g(), c.b()]);
                let p = ui.painter();
                if custom {
                    p.circle_filled(r.center(), 10.0, egui::Color32::from_rgb(l.rgb[0], l.rgb[1], l.rgb[2]));
                    p.circle_stroke(r.center(), 12.5, egui::Stroke::new(2.0, k.accent));
                } else {
                    p.circle_stroke(r.center(), 10.0, egui::Stroke::new(1.2, if resp.hovered() { k.ink } else { k.dim }));
                    p.line_segment([r.center() - egui::vec2(4.0, 0.0), r.center() + egui::vec2(4.0, 0.0)], egui::Stroke::new(1.5, k.dim));
                    p.line_segment([r.center() - egui::vec2(0.0, 4.0), r.center() + egui::vec2(0.0, 4.0)], egui::Stroke::new(1.5, k.dim));
                }
                let resp = resp.on_hover_text(t("s.color_more")).on_hover_cursor(egui::CursorIcon::PointingHand);
                egui::Popup::from_toggle_button_response(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                    let mut c = egui::Color32::from_rgb(l.rgb[0], l.rgb[1], l.rgb[2]);
                    if egui::color_picker::color_picker_color32(ui, &mut c, egui::color_picker::Alpha::Opaque) {
                        l.rgb = [c.r(), c.g(), c.b()];
                    }
                });
            });
            let name = SWATCHES.iter().find(|(c, _)| l.rgb == [c.r(), c.g(), c.b()]).map(|(_, n)| t(n)).unwrap_or(t("s.color_custom"));
            ui.label(egui::RichText::new(format!("{} · #{:02X}{:02X}{:02X}", theme::first_upper(name), l.rgb[0], l.rgb[1], l.rgb[2])).font(theme::bold(12.5)).color(k.ink));
            ui.add_space(10.0);
            kit::section(ui, t("s.bright"));
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                ui.painter().circle_stroke(r.center(), 3.5, egui::Stroke::new(1.3, k.dim));
                ui.spacing_mut().slider_width = (ui.available_width() - 80.0).max(80.0);
                ui.add(egui::Slider::new(&mut l.bright, 0..=100).show_value(false).trailing_fill(true));
                let (r, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                ui.painter().circle_stroke(r.center(), 7.0, egui::Stroke::new(1.5, k.dim));
                ui.label(egui::RichText::new(format!("{} %", l.bright)).font(theme::bold(12.5)).color(k.ink));
            });
            l.led = Led::Color { rgb: l.rgb, bright: l.bright };
        }
        if l.supported == Some(false) {
            ui.add_space(6.0);
            ui.colored_label(theme::warn(), t("s.no_led"));
        }
        if l.led == before {
            return None;
        }
        let led = l.led;
        led.save();
        dlog!("luz -> {led}");
        Some(Change::Led(led))
    }
}

fn tk_modes() -> [egui::Color32; 3] {
    theme::tk().modes
}

/// El dongle dibujado, con la luz como queda: color y brillo con su halo; en automática, los colores de los modos.
fn light_preview(ui: &mut egui::Ui, led: Led) {
    let k = theme::tk();
    let w = ui.available_width().min(420.0);
    let (r, _) = ui.allocate_exact_size(egui::vec2(w, 112.0), egui::Sense::hover());
    let p = ui.painter();
    let cr = egui::CornerRadius::same(if k.hacker { 0 } else { 10 });
    p.rect_filled(r, cr, k.bg);
    p.rect_stroke(r, cr, egui::Stroke::new(1.0, k.line), egui::StrokeKind::Inside);
    let c = r.center() - egui::vec2(0.0, 10.0);
    let body = egui::Rect::from_center_size(c + egui::vec2(14.0, 0.0), egui::vec2(170.0, 34.0));
    let plug = egui::Rect::from_min_size(egui::pos2(body.min.x - 26.0, c.y - 10.0), egui::vec2(26.0, 20.0));
    p.rect_filled(plug, egui::CornerRadius::same(2), egui::Color32::from_rgb(0xB8, 0xBE, 0xC6));
    p.rect_filled(body, egui::CornerRadius::same(6), egui::Color32::from_rgb(0x2A, 0x2F, 0x38));
    let lcd = egui::Rect::from_min_size(body.min + egui::vec2(28.0, 7.0), egui::vec2(82.0, 20.0));
    p.rect_filled(lcd, egui::CornerRadius::same(2), egui::Color32::from_rgb(0x0C, 0x0E, 0x12));
    p.text(lcd.center(), egui::Align2::CENTER_CENTER, "RiotKVM", theme::bold(9.5), theme::VERDE);
    let dot = egui::pos2(body.max.x - 20.0, c.y);
    let (col, a) = match led {
        Led::Off => (egui::Color32::from_rgb(0x50, 0x56, 0x60), 0.0),
        Led::Auto => (k.modes[2], 0.7),
        Led::Color { rgb, bright } => (egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]), 0.25 + 0.75 * bright as f32 / 100.0),
    };
    if a > 0.0 {
        for n in (1..=8).rev() {
            p.circle_filled(dot, 4.0 + n as f32 * 3.6, col.gamma_multiply(a * 0.05));
        }
    }
    p.circle_filled(dot, 5.0, if a > 0.0 { theme::over(egui::Color32::from_rgb(0x2A, 0x2F, 0x38), col.gamma_multiply(0.55 + 0.45 * a)) } else { col });
    let note = match led {
        Led::Auto => t("s.prev_auto"),
        Led::Off => t("s.prev_off"),
        Led::Color { .. } => t("s.prev_color"),
    };
    p.text(egui::pos2(r.center().x, r.max.y - 16.0), egui::Align2::CENTER_CENTER, note, egui::FontId::proportional(11.5), k.dim);
}

/// Tema de la ventana: hacker (el del LCD), claro u oscuro. Se aplica al momento y se guarda.
fn look_tab(ui: &mut egui::Ui, ctx: &egui::Context) -> Option<Change> {
    kit::section(ui, t("s.look_title"));
    let cur = theme::current();
    for th in theme::Theme::ALL {
        let (name, desc) = th.keys();
        let tok = th.tokens();
        let k = theme::tk();
        if kit::option_card(ui, cur == th, k.accent, t(name), t(desc), |ui| {
            // miniatura: fondo, barra y marco del vídeo con el acento del tema
            let (r, _) = ui.allocate_exact_size(egui::vec2(84.0, 52.0), egui::Sense::hover());
            let p = ui.painter();
            let cr = egui::CornerRadius::same(tok.rs);
            p.rect_filled(r, cr, tok.bg);
            p.rect_filled(egui::Rect::from_min_size(r.min, egui::vec2(r.width(), 11.0)), cr, tok.surface);
            p.rect_filled(egui::Rect::from_min_max(r.min + egui::vec2(6.0, 17.0), r.max - egui::vec2(6.0, 6.0)), cr, egui::Color32::BLACK);
            p.rect_stroke(egui::Rect::from_min_max(r.min + egui::vec2(6.0, 17.0), r.max - egui::vec2(6.0, 6.0)), cr, egui::Stroke::new(1.5, tok.accent), egui::StrokeKind::Inside);
            p.rect_stroke(r, cr, egui::Stroke::new(1.0, k.line), egui::StrokeKind::Inside);
        })
        .clicked()
            && cur != th
        {
            theme::set(ctx, th);
            dlog!("tema -> {}", th.code());
        }
    }
    None
}

fn keyboard_tab(ui: &mut egui::Ui, info: &Info) -> Option<Change> {
    if info.ax_missing {
        ui.colored_label(theme::warn(), t("s.ax_missing"));
        if ui.button(t("s.ax_open")).clicked() {
            dlog!("permiso de Accesibilidad: aviso del sistema + Configuración");
            hook::ask_permission();
        }
        ui.add_space(10.0);
    }
    ui.label(egui::RichText::new(t("s.kbd_title")).strong().color(theme::tk().ink));
    ui.add_space(6.0);
    let mut pick = None;
    for n in riotkvm_core::layouts::LAYOUT_NAMES {
        if ui.selectable_label(info.layout == n, riotkvm_core::layouts::layout_label(n)).clicked() && info.layout != n {
            pick = Some(Change::Layout(n));
        }
    }
    pick
}

/// Idioma de la GUI: cada opción en su propio idioma; se aplica al momento.
fn lang_tab(ui: &mut egui::Ui) -> Option<Change> {
    ui.label(egui::RichText::new(t("s.lang_title")).strong().color(theme::tk().ink));
    ui.add_space(6.0);
    let cur = i18n::lang();
    let mut pick = None;
    ui.horizontal(|ui| {
        for l in Lang::ALL {
            if ui.selectable_label(cur == l, l.native_name()).clicked() && cur != l {
                pick = Some(l);
            }
        }
    });
    let l = pick?;
    i18n::set(l);
    dlog!("idioma -> {}", l.code());
    Some(Change::Lang)
}

fn info_tab(ui: &mut egui::Ui, info: &Info) {
    // lo elegido y, en automático, lo que se usa ahora (antes decía «absoluto» con Auto elegido)
    let now = if info.mouse_abs { t("s.abs") } else { t("s.rel_bios") };
    let mouse = match info.mouse_pref {
        crate::app::MousePref::Auto => format!("{} ({now})", t("s.auto").to_lowercase()),
        crate::app::MousePref::Abs => t("s.abs").to_string(),
        crate::app::MousePref::Rel => t("s.rel").to_string(),
    };
    ui.label(tf!("s.info_mouse", mouse));
    ui.label(tf!("s.info_release", hook::ESCAPE_HELP));
    ui.label(tf!("s.info_paste", info.paste_chord));
    // la versión ya sale arriba, en Versiones: aquí solo el enlace
    ui.label(tf!("s.info_link", info.transport));
    ui.add_space(6.0);
    repo_link(ui);
}

/// Enlace al repositorio (código, releases e incidencias).
pub fn repo_link(ui: &mut egui::Ui) {
    let url = format!("https://github.com/{}", riotkvm_flash::release::REPO);
    ui.hyperlink_to(format!("github.com/{}", riotkvm_flash::release::REPO), &url).on_hover_text(url);
}

/// Explicación de cada sistema del servidor (por dónde salen los clics): clave de `i18n`. La usan las tarjetas de
/// Ajustes y las explicaciones del selector de la barra superior.
pub fn os_desc(o: TargetOs) -> &'static str {
    match o {
        TargetOs::Windows => "os.win_d",
        TargetOs::Macos => "os.mac_d",
        TargetOs::LinuxX11 => "os.x11_d",
        TargetOs::LinuxWayland => "os.wl_d",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compat_round_trips_and_maps_os() {
        for o in TargetOs::ALL {
            let c = Compat { os: Some(o), via_rel: o.abs_buttons_via_rel() };
            assert_eq!(Compat::from_text(&c.to_text()), c);
        }
        assert!(!Compat::from_text("os=macos\n").opts().abs_buttons_via_rel);
        assert!(Compat::from_text("os=fedora\nclicks=abs\n").opts().abs_buttons_via_rel, "el SO manda sobre clicks");
        let m = Compat::from_text("os=manual\nclicks=abs\n");
        assert_eq!(m, Compat { os: None, via_rel: false });
        assert_eq!(Compat::from_text(&m.to_text()), m);
        // fichero vacío o raro: Windows (clics por el relativo, el comportamiento de siempre)
        assert_eq!(Compat::from_text(""), Compat::default());
        assert_eq!(Compat::from_text("os=beos"), Compat::default());
        assert!(Compat::default().opts().abs_buttons_via_rel);
    }

    #[test]
    fn light_remembers_color_for_the_color_button() {
        let mut l = Light::new(Led::Auto);
        assert_eq!((l.rgb, l.bright), ([0x00, 0xFF, 0x00], DEFAULT_BRIGHT), "defecto: verde puro al 35 %");
        l.remember(Led::Color { rgb: [1, 2, 3], bright: 9 });
        l.remember(Led::Off);
        assert_eq!((l.led, l.rgb, l.bright), (Led::Off, [1, 2, 3], 9), "volver a Color recupera el último color");
    }
}

