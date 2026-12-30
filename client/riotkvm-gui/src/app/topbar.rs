//! Barra superior: marca, modo del dongle, ratón, sistema del servidor, Capturar y los botones de los paneles.

use super::*;

pub(super) const ESC_KEYS: &[&str] = &["Ctrl", "Shift", "F12"];
pub(super) const STOP_KEYS: &[&str] = &["Ctrl", "Shift", "F11"];

impl App {
    // ---- barra superior: marca · Capturar · ratón · acciones
    pub(super) fn top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) -> Option<crate::share::Act> {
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
                    // modo privado para agentes: junto al modo del dongle (estado del enlace), solo si hay un agente o ya está activo
                    if self.share.agent_here() || self.share.private() {
                        let on = self.share.private();
                        let b = if on {
                            kit::Btn::new(t("sh.private_on")).kind(kit::Kind::Fill(k.warn_fill, k.on_warn_fill)).icon(Icon::Private)
                        } else {
                            kit::Btn::ghost(t("sh.private_short"), false).icon(Icon::Private)
                        };
                        let r = b.small().show(ui);
                        if kit::tip(r, t("sh.private_now"), t("sh.private_tip"), STOP_KEYS, t("tip.stop_note")).clicked() {
                            self.share.set_private(!on);
                        }
                    }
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
                    // · sistema | Teclas · Pegar · Vídeo); a la derecha los paneles (Terminal, Ajustes, Dongle). Los anchos de las zonas son los del fotograma anterior.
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
                });
            });
        act
    }


    /// Confirmación del cambio de modo del dongle: dice qué pierde el servidor mientras se reinicia.
    pub(super) fn confirm_mode(&mut self, ctx: &egui::Context) {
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
}
