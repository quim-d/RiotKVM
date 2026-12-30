//! Barra de estado: cadena del enlace, SD, LEDs, cifras del vídeo, trabajo en curso y avisos.

use super::*;

impl App {
    // ---- barra de estado: cadena de enlace · sd · LEDs · cifras · trabajo · avisos
    pub(super) fn status_bar(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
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
                        ui.label(egui::RichText::new(tf!("bar.errs", errs)).size(12.0).color(k.err));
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
}
