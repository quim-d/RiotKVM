//! Cajón lateral (Vídeo, Pegar, Ajustes, Dongle, Terminal), la paleta «Enviar teclas» y la confirmación de pegados largos.

use super::*;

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

/// Asa del borde izquierdo del cajón: dice que se puede ensanchar arrastrando.
fn grip(p: &egui::Painter, panel: Rect, color: Color32) {
    let c = Pos2::new(panel.left() + 0.5, panel.center().y);
    p.rect_filled(Rect::from_center_size(c, Vec2::new(4.0, 36.0)), 2.0, color);
}

impl App {
    // ---- cajón lateral
    pub(super) fn drawer_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, d: Drawer, action: &mut Option<Action>) {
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
                        let info = crate::settings::Info { layout: &self.layout, mouse_abs: self.mode == MouseMode::Absolute, mouse_pref: self.mouse_pref, paste_chord: self.opts.paste_chord.label(), transport: &self.opts.transport_desc, ax_missing: cfg!(target_os = "macos") && self.opts.hook && !self.hook_ok };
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
    pub(super) fn keys_palette(&mut self, ctx: &egui::Context, action: &mut Option<Action>) {
        let k = theme::tk();
        let q = self.pal_q.trim().to_lowercase();
        let list: Vec<(&str, &str, &str)> = [(t("keys.system"), KEYS_SYSTEM), (t("keys.tty"), KEYS_TTY), (t("keys.fn"), KEYS_BIOS)]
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


    pub(super) fn confirm_paste(&mut self, ctx: &egui::Context, action: &mut Option<Action>) {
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
