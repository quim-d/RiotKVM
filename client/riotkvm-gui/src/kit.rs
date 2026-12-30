//! Componentes de la interfaz (docs/DESIGN.md §8): un solo botón con variantes, teclas dibujadas, control segmentado,
//! chips, tarjetas seleccionables y explicaciones al pasar el ratón. Todo pinta con los tokens de `theme`.

use crate::icons::{self, Icon};
use crate::theme::{self, tk};
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, Vec2};

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// Relleno azul (verde en hacker): una sola acción principal por zona.
    Primary,
    /// Borde y fondo de superficie.
    Secondary,
    /// Solo texto; `true` = activo (abre su panel).
    Ghost(bool),
    /// Borde rojo.
    Danger,
    /// Relleno de un color de estado (capturado, agente...) con su tinta.
    Fill(Color32, Color32),
}

#[derive(Clone, Copy, PartialEq)]
#[allow(dead_code)]
pub enum Size {
    Sm,
    Md,
    Lg,
}

pub struct Btn<'a> {
    text: String,
    icon: Option<Icon>,
    kind: Kind,
    size: Size,
    keys: &'a [&'a str],
    enabled: bool,
    min_w: f32,
}

impl<'a> Btn<'a> {
    pub fn new(text: impl Into<String>) -> Btn<'a> {
        Btn { text: text.into(), icon: None, kind: Kind::Secondary, size: Size::Md, keys: &[], enabled: true, min_w: 0.0 }
    }
    pub fn primary(text: impl Into<String>) -> Btn<'a> {
        Btn::new(text).kind(Kind::Primary)
    }
    pub fn ghost(text: impl Into<String>, on: bool) -> Btn<'a> {
        Btn::new(text).kind(Kind::Ghost(on))
    }
    pub fn danger(text: impl Into<String>) -> Btn<'a> {
        Btn::new(text).kind(Kind::Danger)
    }
    pub fn kind(mut self, k: Kind) -> Self {
        self.kind = k;
        self
    }
    pub fn icon(mut self, i: Icon) -> Self {
        self.icon = Some(i);
        self
    }
    pub fn icon_opt(mut self, i: Option<Icon>) -> Self {
        self.icon = i;
        self
    }
    pub fn size(mut self, s: Size) -> Self {
        self.size = s;
        self
    }
    pub fn small(self) -> Self {
        self.size(Size::Sm)
    }
    #[allow(dead_code)]
    pub fn large(self) -> Self {
        self.size(Size::Lg)
    }
    /// Teclas dibujadas dentro del botón (p. ej. «Soltar ⌃⇧F12»).
    pub fn keys(mut self, k: &'a [&'a str]) -> Self {
        self.keys = k;
        self
    }
    pub fn enabled(mut self, e: bool) -> Self {
        self.enabled = e;
        self
    }
    pub fn min_width(mut self, w: f32) -> Self {
        self.min_w = w;
        self
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let k = tk();
        let (h, pad, fsize, isize) = match self.size {
            Size::Sm => (26.0, 9.0, 12.0, 15.0),
            Size::Md => (32.0, 12.0, 13.0, 17.0),
            Size::Lg => (38.0, 16.0, 14.0, 19.0),
        };
        let ghost = matches!(self.kind, Kind::Ghost(_));
        let font = if ghost && !k.hacker { FontId::new(fsize, egui::FontFamily::Proportional) } else { theme::bold(fsize) };
        let label = if matches!(self.kind, Kind::Ghost(_)) { self.text.clone() } else { theme::case(&self.text) };
        let galley = ui.painter().layout_no_wrap(label, font, Color32::PLACEHOLDER);
        let kw = if self.keys.is_empty() { 0.0 } else { 6.0 + keys_width(ui, self.keys, 11.0) };
        let iw = if self.icon.is_some() { isize + if self.text.is_empty() { 0.0 } else { 7.0 } } else { 0.0 };
        let w = (pad * 2.0 + iw + galley.size().x + kw).max(self.min_w).max(h);
        let sense = if self.enabled { Sense::click() } else { Sense::hover() };
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), sense);
        let (hov, down) = (resp.hovered() && self.enabled, resp.is_pointer_button_down_on() && self.enabled);
        let (mut bg, mut fg, mut stroke) = match self.kind {
            Kind::Primary => (k.btn, k.on_btn, None),
            Kind::Fill(b, f) => (b, f, None),
            Kind::Secondary => (k.sec, k.ink, Some(k.line_strong)),
            Kind::Ghost(on) => (if on { k.ghost_on } else { Color32::TRANSPARENT }, if on { k.accent } else { k.nav }, None),
            Kind::Danger => (Color32::TRANSPARENT, k.err, Some(k.err)),
        };
        if !self.enabled {
            bg = k.dis;
            fg = k.dis_ink;
            stroke = None;
        } else if hov {
            match self.kind {
                Kind::Primary | Kind::Fill(..) => bg = theme::hover_of(if down { theme::hover_of(bg) } else { bg }),
                Kind::Secondary => bg = k.sec_hov,
                Kind::Ghost(on) => {
                    if !on {
                        bg = k.hov;
                        fg = k.ink;
                    }
                }
                Kind::Danger => bg = k.err_tint,
            }
        }
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            let cr = CornerRadius::same(if ghost && k.hacker { 0 } else { k.r });
            p.rect_filled(rect, cr, bg);
            if let Some(s) = stroke {
                p.rect_stroke(rect, cr, Stroke::new(1.0, s), StrokeKind::Inside);
            }
            if ghost && k.hacker && matches!(self.kind, Kind::Ghost(true)) {
                p.line_segment([rect.left_bottom() + Vec2::new(0.0, -1.0), rect.right_bottom() + Vec2::new(0.0, -1.0)], Stroke::new(2.0, k.accent));
            }
            let content_w = iw + galley.size().x + kw;
            let mut x = rect.center().x - content_w / 2.0;
            if let Some(i) = self.icon {
                icons::paint(ui, i, Rect::from_center_size(Pos2::new(x + isize / 2.0, rect.center().y), Vec2::splat(isize)), fg);
                x += iw;
            }
            let gs = galley.size();
            ui.painter().galley(Pos2::new(x, rect.center().y - gs.y / 2.0), galley, fg);
            x += gs.x;
            if !self.keys.is_empty() {
                paint_keys(ui.painter(), Pos2::new(x + 6.0, rect.center().y), self.keys, 11.0, fg, None);
            }
            if resp.has_focus() {
                ui.painter().rect_stroke(rect.expand(2.0), cr, Stroke::new(2.0, k.accent), StrokeKind::Outside);
            }
        }
        if self.enabled {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            resp
        }
    }
}

fn key_galley(ui: &Ui, key: &str, size: f32) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout_no_wrap(key.to_string(), theme::mono(size), Color32::PLACEHOLDER)
}

pub fn keys_width(ui: &Ui, keys: &[&str], size: f32) -> f32 {
    keys.iter().map(|k| key_galley(ui, k, size).size().x + 8.0).sum::<f32>() + 3.0 * (keys.len().saturating_sub(1)) as f32
}

/// Pinta teclas como teclas físicas (borde con el canto inferior más grueso), centradas en vertical en `left_center`.
pub fn paint_keys(p: &egui::Painter, left_center: Pos2, keys: &[&str], size: f32, color: Color32, fill: Option<Color32>) -> f32 {
    let k = tk();
    let mut x = left_center.x;
    for key in keys {
        let g = p.layout_no_wrap(key.to_string(), theme::mono(size), color);
        let r = Rect::from_min_size(Pos2::new(x, left_center.y - (g.size().y + 2.0) / 2.0), Vec2::new(g.size().x + 8.0, g.size().y + 2.0));
        let cr = CornerRadius::same(k.rs.min(3));
        if let Some(f) = fill {
            p.rect_filled(r, cr, f);
        }
        p.rect_stroke(r, cr, Stroke::new(1.0, color.gamma_multiply(0.8)), StrokeKind::Inside);
        p.line_segment([r.left_bottom() + Vec2::new(1.0, -0.5), r.right_bottom() + Vec2::new(-1.0, -0.5)], Stroke::new(1.5, color.gamma_multiply(0.8)));
        p.galley(Pos2::new(r.min.x + 4.0, r.min.y + 1.0), g, color);
        x = r.max.x + 3.0;
    }
    x - left_center.x
}

/// Teclas en una fila de texto.
pub fn keycaps(ui: &mut Ui, keys: &[&str], color: Color32) {
    let k = tk();
    let w = keys_width(ui, keys, 11.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 18.0), Sense::hover());
    paint_keys(ui.painter(), Pos2::new(rect.min.x, rect.center().y), keys, 11.0, color, if k.hacker { None } else { Some(k.key_bg) });
}

/// Explicación al pasar el ratón: título, para qué sirve y, si lo hay, el atajo.
pub fn tip(resp: Response, title: &str, body: &str, keys: &[&str], note: &str) -> Response {
    resp.on_hover_ui(|ui| {
        let k = tk();
        ui.set_max_width(290.0);
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(RichText::new(title).font(theme::bold(13.0)).color(k.ink));
        ui.label(RichText::new(body).color(k.dim));
        if !keys.is_empty() {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                keycaps(ui, keys, k.ink);
                if !note.is_empty() {
                    ui.label(RichText::new(note).color(k.dim).small());
                }
            });
        }
    })
}

/// Etiqueta de aviso: relleno amarillo (ámbar en hacker) con texto oscuro.
pub fn warn_badge(ui: &mut Ui, text: &str) {
    let k = tk();
    let g = ui.painter().layout_no_wrap(text.to_string(), theme::bold(11.0), k.on_warn_fill);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(g.size().x + 14.0, 20.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(k.rs), k.warn_fill);
    ui.painter().galley(Pos2::new(rect.min.x + 7.0, rect.center().y - g.size().y / 2.0), g, k.on_warn_fill);
}

/// Etiqueta de aviso con explicación al pasar el ratón.
pub fn warn_badge_tip(ui: &mut Ui, text: &str, tip: &str) {
    let k = tk();
    let g = ui.painter().layout_no_wrap(text.to_string(), theme::bold(11.0), k.on_warn_fill);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(g.size().x + 14.0, 20.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(k.rs), k.warn_fill);
    ui.painter().galley(Pos2::new(rect.min.x + 7.0, rect.center().y - g.size().y / 2.0), g, k.on_warn_fill);
    resp.on_hover_text(tip);
}

/// Título de sección del cajón: pequeño, gris, en mayúsculas.
pub fn section(ui: &mut Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(text.to_uppercase()).font(theme::bold(11.0)).color(tk().dim));
}

/// Tarjeta seleccionable (opciones con descripción). Devuelve el clic.
pub fn option_card(ui: &mut Ui, selected: bool, accent: Color32, title: &str, desc: &str, lead: impl FnOnce(&mut Ui)) -> Response {
    let k = tk();
    let id = ui.next_auto_id();
    let hovered = ui.ctx().read_response(id).map(|r| r.hovered()).unwrap_or(false);
    let fill = if selected { theme::tint(accent) } else if hovered { k.hov } else { Color32::TRANSPARENT };
    let inner = egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, if selected { accent } else { k.line }))
        .corner_radius(CornerRadius::same(k.r))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                lead(ui);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(title).font(theme::bold(13.0)).color(k.ink));
                    if !desc.is_empty() {
                        ui.label(RichText::new(desc).color(k.dim).size(12.0));
                    }
                });
            });
        });
    ui.interact(inner.response.rect, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Punto de estado de la cadena de enlace.
pub fn dot(p: &egui::Painter, c: Pos2, color: Color32, filled: bool) {
    let k = tk();
    if k.hacker {
        let r = Rect::from_center_size(c, Vec2::splat(8.0));
        if filled {
            p.rect_filled(r, 0.0, color);
        } else {
            p.rect_stroke(r, 0.0, Stroke::new(1.0, color), StrokeKind::Inside);
        }
    } else if filled {
        p.circle_filled(c, 4.0, color);
    } else {
        p.circle_stroke(c, 3.5, Stroke::new(1.2, color));
    }
}

/// Texto centrado (mensajes sobre el vídeo).
pub fn center_text(p: &egui::Painter, pos: Pos2, text: &str, size: f32, color: Color32) {
    p.text(pos, Align2::CENTER_CENTER, text, theme::regular(size), color);
}

/// Barra de pestañas con subrayado: la elegida en acento y negrita con una raya de 2 px apoyada en la línea de abajo;
/// el hover solo oscurece el texto (nunca pinta fondo: no se confunde con la elegida). Devuelve la pestaña pulsada.
pub fn tabs(ui: &mut Ui, items: &[&str], selected: usize, enabled: bool) -> Option<usize> {
    let k = tk();
    let mut out = None;
    let top = ui.cursor().min.y;
    let h = 30.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 18.0;
        for (i, &label) in items.iter().enumerate() {
            let on = i == selected;
            let font = if on { theme::bold(13.0) } else { theme::regular(13.0) };
            let g = ui.painter().layout_no_wrap(theme::case(label), font, Color32::PLACEHOLDER);
            let sense = if enabled { Sense::click() } else { Sense::hover() };
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(g.size().x, h), sense);
            let hov = enabled && resp.hovered();
            let fg = if on { k.accent } else if hov { k.ink } else { k.nav };
            ui.painter().galley(Pos2::new(rect.min.x, rect.center().y - g.size().y / 2.0 - 1.0), g, fg);
            if on {
                ui.painter().line_segment([Pos2::new(rect.min.x, rect.max.y - 1.0), Pos2::new(rect.max.x, rect.max.y - 1.0)], Stroke::new(2.0, k.accent));
            }
            if resp.has_focus() {
                ui.painter().rect_stroke(rect.expand(2.0), CornerRadius::same(k.rs), Stroke::new(2.0, k.accent), StrokeKind::Outside);
            }
            if resp.clicked() && !on {
                out = Some(i);
            }
            if enabled {
                resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            }
        }
    });
    // la línea de la barra, pegada a las pestañas (la raya de la elegida va encima)
    let y = top + h;
    ui.painter().line_segment([Pos2::new(ui.max_rect().min.x, y), Pos2::new(ui.max_rect().max.x, y)], Stroke::new(1.0, k.line));
    out
}

/// Lista de secciones en columna (Ajustes): la elegida con barra de acento a la izquierda, texto en tinta y negrita;
/// el hover solo cambia el color del texto. Devuelve la sección pulsada.
pub fn nav(ui: &mut Ui, items: &[(Icon, &str)], selected: usize, width: f32) -> Option<usize> {
    let k = tk();
    let mut out = None;
    ui.vertical(|ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 2.0;
        for (i, &(icon, label)) in items.iter().enumerate() {
            let on = i == selected;
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 30.0), Sense::click());
            let hov = resp.hovered();
            let fg = if on { k.ink } else if hov { k.ink } else { k.nav };
            let p = ui.painter();
            if on {
                p.rect_filled(rect, CornerRadius::same(if k.hacker { 0 } else { k.rs }), k.hov);
                p.rect_filled(Rect::from_min_size(rect.min + Vec2::new(0.0, 6.0), Vec2::new(3.0, rect.height() - 12.0)), CornerRadius::same(if k.hacker { 0 } else { 2 }), k.accent);
            }
            let ic = if on { k.accent } else { fg };
            icons::paint(ui, icon, Rect::from_center_size(Pos2::new(rect.min.x + 18.0, rect.center().y), Vec2::splat(15.0)), ic);
            let font = if on { theme::bold(13.0) } else { theme::regular(13.0) };
            let g = ui.painter().layout(theme::case(label), font, fg, width - 36.0);
            ui.painter().galley(Pos2::new(rect.min.x + 32.0, rect.center().y - g.size().y / 2.0), g, fg);
            if resp.has_focus() {
                ui.painter().rect_stroke(rect.expand(1.0), CornerRadius::same(k.rs), Stroke::new(2.0, k.accent), StrokeKind::Outside);
            }
            if resp.clicked() && !on {
                out = Some(i);
            }
            resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
    });
    out
}

/// Marca de una opción del control compacto.
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub enum Mark {
    None,
    Icon(Icon),
    Os(riotkvm_core::session::TargetOs),
}

/// Opción del control compacto: marca, texto (puede ir vacío: solo la marca) y un apunte en acento (p. ej. «abs»).
pub struct Seg {
    pub mark: Mark,
    pub label: String,
    pub sub: Option<String>,
}

/// Control segmentado compacto y secundario (barra superior): 24 px de alto, sin fondo, solo un borde fino; la opción
/// elegida lleva un tinte suave del acento y su marca en acento. Cada opción mide al menos 30 px de ancho para
/// pulsarla rápido. Devuelve la pulsada y las respuestas (para sus explicaciones).
pub fn seg_compact(ui: &mut Ui, items: &[Seg], selected: Option<usize>) -> (Option<usize>, Vec<Response>) {
    let k = tk();
    let h = 24.0;
    let mut picked = None;
    let mut resps = Vec::new();
    let cr = CornerRadius::same(if k.hacker { 0 } else { k.rs });
    let inner = egui::Frame::new()
        .stroke(Stroke::new(1.0, if k.hacker { theme::VERDE_OSC } else { k.line }))
        .corner_radius(cr)
        .inner_margin(egui::Margin::same(1))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.horizontal(|ui| {
                for (n, it) in items.iter().enumerate() {
                    let on = Some(n) == selected;
                    let g = (!it.label.is_empty()).then(|| ui.painter().layout_no_wrap(theme::case(&it.label), if on { theme::bold(11.5) } else { theme::regular(11.5) }, Color32::PLACEHOLDER));
                    let sg = it.sub.as_ref().map(|s| ui.painter().layout_no_wrap(s.clone(), theme::regular(10.5), Color32::PLACEHOLDER));
                    let mw = if matches!(it.mark, Mark::None) { 0.0 } else { 15.0 };
                    let gap = if mw > 0.0 && g.is_some() { 5.0 } else { 0.0 };
                    let content = mw + gap + g.as_ref().map(|g| g.size().x).unwrap_or(0.0) + sg.as_ref().map(|s| s.size().x + 3.0).unwrap_or(0.0);
                    let w = (content + 16.0).max(30.0);
                    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h - 2.0), Sense::click());
                    let hov = resp.hovered();
                    let bg = if on { if k.hacker { theme::VERDE_OSC } else { theme::tint(k.accent) } } else if hov && !k.hacker { k.hov } else { Color32::TRANSPARENT };
                    let icr = CornerRadius::same(if k.hacker { 0 } else { k.rs.saturating_sub(1) });
                    ui.painter().rect_filled(rect, icr, bg);
                    let fg = if on { k.accent } else if hov { k.ink } else { k.dim };
                    let mut x = rect.center().x - content / 2.0;
                    let mrect = Rect::from_min_size(Pos2::new(x, rect.center().y - 7.5), Vec2::splat(15.0));
                    match it.mark {
                        Mark::None => {}
                        Mark::Icon(i) => icons::paint(ui, i, mrect, fg),
                        Mark::Os(os) => icons::paint_os(ui, os, mrect, fg, if bg == Color32::TRANSPARENT { k.surface } else { theme::over(k.surface, bg) }),
                    }
                    x += mw + gap;
                    if let Some(g) = g {
                        let gw = g.size().x;
                        ui.painter().galley(Pos2::new(x, rect.center().y - g.size().y / 2.0), g, fg);
                        x += gw;
                    }
                    if let Some(s) = sg {
                        ui.painter().galley(Pos2::new(x + 3.0, rect.center().y - s.size().y / 2.0), s, if on { k.accent } else { k.dim });
                    }
                    if resp.has_focus() {
                        ui.painter().rect_stroke(rect.expand(1.0), icr, Stroke::new(2.0, k.accent), StrokeKind::Outside);
                    }
                    if resp.clicked() {
                        picked = Some(n);
                    }
                    resps.push(resp.on_hover_cursor(egui::CursorIcon::PointingHand));
                }
            });
        });
    let _ = inner;
    (picked, resps)
}

/// Chip que abre un menú (modo del dongle): como `chip`, con una flecha hacia abajo y clicable.
pub fn chip_menu(ui: &mut Ui, text: &str, color: Color32, enabled: bool) -> Response {
    let k = tk();
    let g = ui.painter().layout_no_wrap(theme::case(text), theme::bold(12.0), color);
    let dot = if k.hacker { 0.0 } else { 13.0 };
    let caret = if enabled { 14.0 } else { 0.0 };
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(g.size().x + 20.0 + dot + caret, 24.0), sense);
    let cr = if k.hacker { CornerRadius::ZERO } else { CornerRadius::same(12) };
    let p = ui.painter();
    let hov = enabled && resp.hovered();
    if k.hacker {
        p.rect_stroke(rect, cr, Stroke::new(if hov { 2.0 } else { 1.0 }, color), StrokeKind::Inside);
    } else {
        p.rect_filled(rect, cr, if hov { color.gamma_multiply(0.22) } else { theme::tint(color) });
        p.circle_filled(Pos2::new(rect.min.x + 13.0, rect.center().y), 3.5, color);
    }
    p.galley(Pos2::new(rect.min.x + 10.0 + dot, rect.center().y - g.size().y / 2.0), g, color);
    if enabled {
        let c = Pos2::new(rect.max.x - 13.0, rect.center().y + 1.0);
        p.line_segment([c + Vec2::new(-3.5, -2.0), c], Stroke::new(1.6, color));
        p.line_segment([c, c + Vec2::new(3.5, -2.0)], Stroke::new(1.6, color));
    }
    if resp.has_focus() {
        p.rect_stroke(rect.expand(2.0), cr, Stroke::new(2.0, k.accent), StrokeKind::Outside);
    }
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}
