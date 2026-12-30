//! Identidad visual RiotKVM (docs/DESIGN.md): tres temas con los mismos tokens.
//!
//! - **Hacker**: el del LCD del dongle (negro, verde fósforo, ámbar/cian/verde por modo, monoespaciada, sin esquinas).
//! - **Claro** y **Oscuro**: una sola paleta fría (rampa neutra + tonos 400/600). El claro usa los pasos 600 y el oscuro
//!   los 400; el azul de acción `#006FFF` es el mismo en ambos. Sin naranjas ni marrones: los avisos van en amarillo
//!   limón como relleno con texto oscuro, nunca como color de texto.
//!
//! Lo que significa cada color no cambia entre temas: azul (o ámbar en hacker) = lo tienes tú, magenta = el agente,
//! verde = bien, rojo = error, amarillo = espera/aviso. El tema elegido se guarda en `theme.txt`.

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow, Stroke, TextStyle};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::Arc;

// ---- paleta del LCD (tema hacker; también la usan los iconos PNG de modo)
pub const NEGRO: Color32 = Color32::from_rgb(0x00, 0x00, 0x00);
pub const VERDE: Color32 = Color32::from_rgb(0x00, 0xFF, 0x46);
pub const VERDE_OSC: Color32 = Color32::from_rgb(0x00, 0x5A, 0x1E);
pub const AMBAR: Color32 = Color32::from_rgb(0xFF, 0xB0, 0x00);
pub const CIAN: Color32 = Color32::from_rgb(0x00, 0xDC, 0xFF);
pub const MAGENTA: Color32 = Color32::from_rgb(0xFF, 0x00, 0xC8);
pub const ROJO: Color32 = Color32::from_rgb(0xFF, 0x28, 0x28);
pub const HUESO: Color32 = Color32::from_rgb(0xD2, 0xFF, 0xD7);
pub const GRIS: Color32 = Color32::from_rgb(0x6E, 0x78, 0x6E);

const fn c(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Rampa neutra fría común a claro y oscuro.
mod n {
    use super::c;
    use eframe::egui::Color32;
    pub const N0: Color32 = c(0xFFFFFF);
    pub const N50: Color32 = c(0xF5F6F8);
    pub const N100: Color32 = c(0xECEEF2);
    pub const N200: Color32 = c(0xE0E3E9);
    pub const N300: Color32 = c(0xCAD0D8);
    pub const N400: Color32 = c(0x9CA3AE);
    pub const N500: Color32 = c(0x646C78);
    pub const N600: Color32 = c(0x4B525D);
    pub const N700: Color32 = c(0x343940);
    pub const N800: Color32 = c(0x24282E);
    pub const N850: Color32 = c(0x1C1F24);
    pub const N900: Color32 = c(0x15171B);
    pub const N950: Color32 = c(0x0E1013);
}
/// Tonos: (paso 400, paso 600).
const BLUE: (Color32, Color32) = (c(0x4C9BFF), c(0x006FFF));
const GREEN: (Color32, Color32) = (c(0x3DCC6B), c(0x147A3A));
const MAGENTA_P: (Color32, Color32) = (c(0xEE5CC6), c(0xA8208A));
const TEAL: (Color32, Color32) = (c(0x38C6DE), c(0x0A7286));
const VIOLET: (Color32, Color32) = (c(0x9B87FF), c(0x6847E0));
const RED: (Color32, Color32) = (c(0xFF6B66), c(0xC62F28));
const YELLOW: Color32 = c(0xFFD43B);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    Hacker = 0,
    Claro = 1,
    Oscuro = 2,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::Hacker, Theme::Claro, Theme::Oscuro];
    pub fn code(self) -> &'static str {
        match self {
            Theme::Hacker => "hacker",
            Theme::Claro => "light",
            Theme::Oscuro => "dark",
        }
    }
    fn from_code(s: &str) -> Option<Theme> {
        Theme::ALL.into_iter().find(|t| t.code() == s.trim())
    }
    /// Clave i18n del nombre y de la descripción.
    pub fn keys(self) -> (&'static str, &'static str) {
        match self {
            Theme::Hacker => ("th.hacker", "th.hacker_d"),
            Theme::Claro => ("th.light", "th.light_d"),
            Theme::Oscuro => ("th.dark", "th.dark_d"),
        }
    }
    pub fn tokens(self) -> &'static Tokens {
        match self {
            Theme::Hacker => &HACKER,
            Theme::Claro => &CLARO,
            Theme::Oscuro => &OSCURO,
        }
    }
}

/// Tokens semánticos: la GUI pinta siempre con estos, nunca con un color suelto.
pub struct Tokens {
    pub hacker: bool,
    pub bg: Color32,
    pub surface: Color32,
    pub raised: Color32,
    pub card: Color32,
    pub field: Color32,
    pub line: Color32,
    pub line_strong: Color32,
    pub ink: Color32,
    pub dim: Color32,
    pub accent: Color32,
    pub nav: Color32,
    /// Datos (valores) en paneles.
    pub data: Color32,
    pub btn: Color32,
    pub on_btn: Color32,
    pub sec: Color32,
    pub sec_hov: Color32,
    pub hov: Color32,
    pub ghost_on: Color32,
    pub dis: Color32,
    pub dis_ink: Color32,
    pub ok: Color32,
    pub err: Color32,
    pub err_tint: Color32,
    pub agent: Color32,
    pub on_agent: Color32,
    /// «Lo tienes tú» (capturado).
    pub cap: Color32,
    pub on_cap: Color32,
    pub warn_fill: Color32,
    pub on_warn_fill: Color32,
    pub modes: [Color32; 3],
    pub key_bg: Color32,
    pub led_on: Color32,
    pub off: Color32,
    pub ok_line: Color32,
    pub neutral: Color32,
    pub video_bg: Color32,
    pub r: u8,
    pub rs: u8,
    pub rl: u8,
    /// Etiquetas de botones y títulos en mayúsculas (hacker).
    pub upper: bool,
    pub shadow: bool,
    /// Pasar el ratón por un botón relleno: aclarar (oscuro/hacker) u oscurecer (claro).
    pub hover_lighten: bool,
}

const HACKER: Tokens = Tokens {
    hacker: true,
    bg: NEGRO,
    surface: NEGRO,
    raised: NEGRO,
    card: NEGRO,
    field: NEGRO,
    line: c(0x1F2A1F),
    line_strong: VERDE_OSC,
    ink: HUESO,
    dim: GRIS,
    accent: VERDE,
    nav: VERDE,
    data: CIAN,
    btn: VERDE,
    on_btn: NEGRO,
    sec: NEGRO,
    sec_hov: c(0x06120A),
    hov: c(0x06120A),
    ghost_on: c(0x0B2414),
    dis: c(0x141814),
    dis_ink: GRIS,
    ok: VERDE,
    err: ROJO,
    err_tint: c(0x2A0808),
    agent: MAGENTA,
    on_agent: NEGRO,
    cap: AMBAR,
    on_cap: NEGRO,
    warn_fill: AMBAR,
    on_warn_fill: NEGRO,
    modes: [AMBAR, CIAN, VERDE],
    key_bg: NEGRO,
    led_on: AMBAR,
    off: c(0x2A332A),
    ok_line: VERDE_OSC,
    neutral: GRIS,
    video_bg: NEGRO,
    r: 0,
    rs: 0,
    rl: 0,
    upper: true,
    shadow: false,
    hover_lighten: true,
};

const CLARO: Tokens = Tokens {
    hacker: false,
    bg: n::N50,
    surface: n::N0,
    raised: n::N0,
    card: n::N50,
    field: n::N0,
    line: n::N200,
    line_strong: n::N300,
    ink: n::N850,
    dim: n::N500,
    accent: BLUE.1,
    nav: n::N600,
    data: n::N850,
    btn: BLUE.1,
    on_btn: n::N0,
    sec: n::N0,
    sec_hov: n::N50,
    hov: n::N100,
    ghost_on: c(0xE6F0FF),
    dis: n::N100,
    dis_ink: n::N400,
    ok: GREEN.1,
    err: RED.1,
    err_tint: c(0xFDECEB),
    agent: MAGENTA_P.1,
    on_agent: n::N0,
    cap: BLUE.1,
    on_cap: n::N0,
    warn_fill: YELLOW,
    on_warn_fill: n::N850,
    modes: [VIOLET.1, TEAL.1, GREEN.1],
    key_bg: n::N50,
    led_on: BLUE.1,
    off: n::N300,
    ok_line: c(0xB9E2C6),
    neutral: n::N500,
    video_bg: n::N100,
    r: 6,
    rs: 4,
    rl: 12,
    upper: false,
    shadow: true,
    hover_lighten: false,
};

const OSCURO: Tokens = Tokens {
    hacker: false,
    bg: n::N950,
    surface: n::N900,
    raised: n::N850,
    card: n::N850,
    field: n::N950,
    line: n::N800,
    line_strong: n::N700,
    ink: n::N100,
    dim: n::N400,
    accent: BLUE.0,
    nav: n::N300,
    data: n::N100,
    btn: BLUE.1,
    on_btn: n::N0,
    sec: n::N850,
    sec_hov: n::N800,
    hov: n::N800,
    ghost_on: c(0x16294A),
    dis: n::N800,
    dis_ink: n::N500,
    ok: GREEN.0,
    err: RED.0,
    err_tint: c(0x3A1A1A),
    agent: MAGENTA_P.0,
    on_agent: n::N900,
    cap: BLUE.0,
    on_cap: n::N950,
    warn_fill: YELLOW,
    on_warn_fill: n::N850,
    modes: [VIOLET.0, TEAL.0, GREEN.0],
    key_bg: n::N800,
    led_on: BLUE.0,
    off: n::N700,
    ok_line: c(0x1F4A2E),
    neutral: n::N400,
    video_bg: c(0x0A0B0D),
    r: 6,
    rs: 4,
    rl: 12,
    upper: false,
    shadow: true,
    hover_lighten: true,
};

const FILE: &str = "theme.txt";
/// 255 = sin cargar.
static CUR: AtomicU8 = AtomicU8::new(255);

pub fn current() -> Theme {
    match CUR.load(Relaxed) {
        0 => Theme::Hacker,
        1 => Theme::Claro,
        2 => Theme::Oscuro,
        _ => {
            // (pruebas/capturas) RIOTKVM_GUI_THEME=hacker|light|dark manda sobre el guardado
            let t = riotkvm_core::config::env("GUI_THEME")
                .and_then(|s| Theme::from_code(&s))
                .or_else(|| riotkvm_core::config::load(FILE).and_then(|s| Theme::from_code(&s)))
                .unwrap_or(Theme::Claro);
            CUR.store(t as u8, Relaxed);
            t
        }
    }
}

/// Tokens del tema en uso.
pub fn tk() -> &'static Tokens {
    current().tokens()
}

/// Cambia de tema en caliente y lo guarda.
pub fn set(ctx: &egui::Context, t: Theme) {
    CUR.store(t as u8, Relaxed);
    riotkvm_core::config::save(FILE, t.code());
    apply(ctx);
}

/// Texto de botón o título: en mayúsculas en el tema hacker.
pub fn case(s: &str) -> String {
    if tk().upper {
        s.to_uppercase()
    } else {
        s.to_string()
    }
}

/// Fuente seminegrita (títulos, botones).
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}
pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}
pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// Relleno de un color al 12 % sobre la superficie (chips y fondos suaves). En hacker: transparente.
pub fn tint(col: Color32) -> Color32 {
    if tk().hacker {
        Color32::TRANSPARENT
    } else {
        Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 31)
    }
}

/// Color al pasar el ratón por un relleno.
pub fn hover_of(col: Color32) -> Color32 {
    let k = tk();
    let target = if k.hover_lighten { Color32::WHITE } else { Color32::BLACK };
    col.lerp_to_gamma(target, if k.hacker { 0.15 } else { 0.08 })
}

/// (nombre del modo, color) según la letra A/B/C del dongle.
pub fn mode_style(m: Option<&str>) -> (&'static str, Color32) {
    let k = tk();
    match m {
        Some("A") => ("CARGO", k.modes[0]),
        Some("B") => ("BOARDING", k.modes[1]),
        Some("C") => ("FULL", k.modes[2]),
        _ => ("---", k.neutral),
    }
}

fn fonts(hacker: bool) -> FontDefinitions {
    let mut f = FontDefinitions::default();
    let add = |f: &mut FontDefinitions, name: &str, bytes: &'static [u8]| {
        f.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
    };
    add(&mut f, "inter", include_bytes!("../assets/fonts/Inter-Regular.ttf"));
    add(&mut f, "inter-sb", include_bytes!("../assets/fonts/Inter-SemiBold.ttf"));
    add(&mut f, "jbm", include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"));
    add(&mut f, "jbm-b", include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf"));
    // las de egui quedan detrás como respaldo (símbolos ⌃⇧⌘, flechas, acentos fuera del subconjunto latino)
    let fallback_prop = f.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let fallback_mono = f.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    let (body, strong) = if hacker { ("jbm", "jbm-b") } else { ("inter", "inter-sb") };
    let chain = |first: &str| {
        let mut v = vec![first.to_string()];
        v.extend(fallback_prop.iter().cloned());
        v
    };
    f.families.insert(FontFamily::Proportional, chain(body));
    f.families.insert(FontFamily::Name("bold".into()), chain(strong));
    let mut m = vec!["jbm".to_string()];
    m.extend(fallback_mono);
    f.families.insert(FontFamily::Monospace, m.clone());
    // negrita del terminal
    let mut mb = vec!["jbm-b".to_string()];
    mb.extend(m.into_iter().skip(1));
    f.families.insert(FontFamily::Name("mono-b".into()), mb);
    f
}

pub fn apply(ctx: &egui::Context) {
    let k = tk();
    let mut v = if k.hacker || current() == Theme::Oscuro { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.override_text_color = Some(k.ink);
    v.panel_fill = k.bg;
    v.window_fill = k.raised;
    v.extreme_bg_color = k.field;
    v.faint_bg_color = k.card;
    v.code_bg_color = k.card;
    v.window_stroke = Stroke::new(1.0, if k.hacker { k.accent } else { k.line });
    v.selection.bg_fill = if k.hacker { VERDE_OSC } else { k.ghost_on };
    v.selection.stroke = Stroke::new(1.0, k.accent);
    v.hyperlink_color = k.accent;
    v.warn_fg_color = if k.hacker { AMBAR } else { k.ink };
    v.error_fg_color = k.err;
    let shadow = if k.shadow { Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(if current() == Theme::Oscuro { 140 } else { 36 }) } } else { Shadow::NONE };
    v.window_shadow = shadow;
    v.popup_shadow = shadow;
    v.window_corner_radius = CornerRadius::same(k.rl);
    v.menu_corner_radius = CornerRadius::same(k.r);
    let w = &mut v.widgets;
    for (wv, stroke, fg, bg) in [
        (&mut w.noninteractive, k.line, k.ink, k.surface),
        (&mut w.inactive, k.line_strong, if k.hacker { k.accent } else { k.ink }, k.sec),
        (&mut w.hovered, if k.hacker { k.accent } else { k.line_strong }, k.ink, k.sec_hov),
        (&mut w.active, k.accent, if k.hacker { NEGRO } else { k.ink }, if k.hacker { k.accent } else { k.hov }),
        (&mut w.open, k.accent, k.ink, k.ghost_on),
    ] {
        wv.corner_radius = CornerRadius::same(k.rs);
        wv.bg_stroke = Stroke::new(1.0, stroke);
        wv.fg_stroke = Stroke::new(1.0, fg);
        wv.bg_fill = bg;
        wv.weak_bg_fill = bg;
        wv.expansion = 0.0;
    }
    w.noninteractive.bg_stroke = Stroke::new(1.0, k.line);
    // fondo de raíles y casillas (slider, checkbox, radio): visible sobre la superficie; los botones usan weak_bg_fill
    w.inactive.bg_fill = if k.hacker { k.ghost_on } else { k.hov };
    w.hovered.bg_fill = if k.hacker { k.ghost_on } else { k.line };
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, v.clone());
    ctx.set_visuals_of(egui::Theme::Light, v);
    ctx.set_fonts(fonts(k.hacker));
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Heading, FontId::new(16.0, FontFamily::Name("bold".into()))),
            (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(12.5, FontFamily::Monospace)),
            (TextStyle::Button, FontId::new(13.0, FontFamily::Proportional)),
            (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
        s.spacing.interact_size.y = 28.0;
        // explicaciones al pasar el ratón: salen enseguida y se van al instante
        s.interaction.tooltip_delay = 0.1;
        s.interaction.show_tooltips_only_when_still = false;
    });
}

/// Texto de aviso: ámbar en hacker; en claro/oscuro el amarillo no se usa como texto (se lee mal y sale marrón), así
/// que el aviso va en el color de tinta y, donde importa, con un chip amarillo al lado.
pub fn warn() -> Color32 {
    if tk().hacker {
        AMBAR
    } else {
        tk().ink
    }
}

/// `top` (con su alfa) compuesto sobre `base` opaco: el color que se ve de verdad.
pub fn over(base: Color32, top: Color32) -> Color32 {
    let t = top.to_srgba_unmultiplied();
    let a = t[3] as f32 / 255.0;
    let mix = |b: u8, c: u8| (b as f32 * (1.0 - a) + c as f32 * a).round() as u8;
    Color32::from_rgb(mix(base.r(), t[0]), mix(base.g(), t[1]), mix(base.b(), t[2]))
}

/// Primera letra en mayúscula («cian» -> «Cian»).
pub fn first_upper(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}
