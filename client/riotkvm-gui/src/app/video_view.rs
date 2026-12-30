//! El vídeo con su pestaña de estado encima (quién manda, qué hacer) y el aviso de señal en negro.

use super::*;

/// Segundos en negro antes de avisar.
const BLACK_WARN: Duration = Duration::from_secs(3);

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
    pub(super) fn video_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) -> (Rect, bool, bool, Option<crate::share::Act>) {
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
                        ui.add(egui::Label::new(egui::RichText::new(if info.is_empty() { self.video.desc.clone() } else { info }).size(11.0).color(k.dim)).truncate());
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
}
