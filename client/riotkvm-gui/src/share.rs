//! Control compartido con los agentes (CLI, MCP...): quién manda, permisos, modo privado e historial.
//!
//! La ventana es la única dueña del dongle y de la capturadora; los agentes entran por el socket local (`riotkvm_core::hub`).

use crate::i18n::t;
use crate::{theme, tf};
use eframe::egui::{self, Color32, Key, Modifiers, RichText};
use riotkvm_core::hub::{self, Control, Holder, Server, SessionHost, Why};
use riotkvm_core::session::Cmd;
use riotkvm_video::shot::{Tap, TapScreen};
use std::sync::mpsc::Sender;
use std::sync::Arc;

pub const STOP_HELP: &str = "Ctrl+Shift+F11";

pub struct Share {
    control: Arc<Control>,
    /// `None` = no se comparte (mock, otro proceso ya lo hace o el socket falló).
    server: Option<Server>,
    pub error: Option<String>,
    history: bool,
}

/// Lo que la ventana debe hacer tras un cambio de control.
#[derive(PartialEq)]
pub enum Act {
    /// Soltar todo lo que el agente tuviera pulsado.
    Release,
    /// Dejar de capturar: el siguiente movimiento de la persona volvería a quitar el control.
    Uncapture,
}

/// Si el servicio en segundo plano tiene el dongle, se lo pide. Antes de abrir el enlace.
pub fn take_over_from_daemon() {
    if let Ok(Some(mut h)) = hub::connect(None, &hub::Who { name: "ventana".into() }) {
        if h.info.host == "daemon" {
            if let Err(e) = h.quit() {
                eprintln!("riotkvm-gui: {e}");
            }
        }
    }
}

impl Share {
    pub fn new(enabled: bool, tx: Sender<Cmd>, tap: Arc<Tap>, ctx: &egui::Context) -> Share {
        let control = Control::new(true);
        let c = ctx.clone();
        control.set_notify(move || c.request_repaint());
        let mut s = Share { control: control.clone(), server: None, error: None, history: false };
        if enabled {
            match hub::serve(None, Arc::new(SessionHost::new(tx, control.clone())), Arc::new(TapScreen { tap }), control) {
                Ok(Some(srv)) => s.server = Some(srv),
                Ok(None) => s.error = Some(t("sh.other").into()),
                Err(e) => s.error = Some(tf!("sh.err", e)),
            }
        }
        s
    }

    /// Atajo de «Parar agente». Se consume: no llega al servidor.
    pub fn shortcut(&self, ctx: &egui::Context) -> Option<Act> {
        if self.server.is_none() || !ctx.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::F11)) {
            return None;
        }
        self.control.take(Why::Stopped);
        Some(Act::Release)
    }

    /// Menú «Agente» de la barra superior.
    pub fn menu(&mut self, ui: &mut egui::Ui) {
        if self.server.is_none() {
            return;
        }
        ui.menu_button(t("sh.menu"), |ui| {
            let mut private = self.control.private();
            if ui.checkbox(&mut private, t("sh.private")).on_hover_text(t("sh.private_tip")).changed() {
                self.control.set_private(private);
            }
            if ui.button(t("sh.history")).clicked() {
                self.history = true;
                ui.close();
            }
            if ui.button(t("sh.forget")).on_hover_text(t("sh.forget_tip")).clicked() {
                self.control.forget_permissions();
                ui.close();
            }
        });
    }

    /// Franja con el turno. Solo se ve si hay un agente o si la persona le ha quitado el control.
    pub fn bar(&mut self, ui: &mut egui::Ui) -> Option<Act> {
        let (holder, agent) = (self.control.holder(), self.control.active_agent());
        if self.server.is_none() || (agent.is_none() && holder == Holder::Agent) {
            return None;
        }
        let mut act = None;
        let col = match holder {
            Holder::Agent => theme::MAGENTA,
            Holder::Human(Why::Stopped) => theme::ROJO,
            Holder::Human(_) => theme::VERDE,
        };
        egui::Panel::top("agent").frame(egui::Frame::new().fill(theme::NEGRO).inner_margin(egui::Margin::symmetric(8, 4)).stroke(egui::Stroke::new(1.0, col))).show(ui, |ui| {
            ui.horizontal(|ui| {
                match holder {
                    Holder::Agent => {
                        ui.label(RichText::new(tf!("sh.turn_agent", agent.unwrap_or_default())).strong().color(col));
                        if ui.button(RichText::new(t("sh.stop")).strong().color(theme::ROJO)).on_hover_text(tf!("sh.stop_tip", STOP_HELP)).clicked() {
                            self.control.take(Why::Stopped);
                            act = Some(Act::Release);
                        }
                        if ui.button(t("sh.take")).clicked() {
                            self.control.take(Why::Button);
                            act = Some(Act::Release);
                        }
                        if let Some(h) = self.control.history().iter().rev().find(|h| !h.agent.is_empty()) {
                            ui.label(RichText::new(&h.what).color(theme::GRIS));
                        }
                    }
                    Holder::Human(why) => {
                        ui.label(RichText::new(t(if why == Why::Stopped { "sh.turn_stopped" } else { "sh.turn_you" })).strong().color(col));
                        if ui.button(t("sh.give")).on_hover_text(t("sh.give_tip")).clicked() {
                            self.control.give_back();
                            act = Some(Act::Uncapture);
                        }
                        if self.control.private() {
                            ui.label(RichText::new(t("sh.private_on")).strong().color(theme::AMBAR));
                        }
                    }
                }
            });
        });
        act
    }

    /// Peticiones de permiso e historial.
    pub fn windows(&mut self, ctx: &egui::Context) {
        if let Some(name) = self.control.asking().first() {
            egui::Window::new(t("sh.ask_title")).id(egui::Id::unique("agent-ask")).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO).show(ctx, |ui| {
                ui.label(RichText::new(tf!("sh.ask", name)).size(16.0).color(theme::AMBAR));
                ui.label(t("sh.ask_what"));
                ui.horizontal(|ui| {
                    if ui.button(t("sh.allow")).clicked() {
                        self.control.answer(name, true, false);
                    }
                    if ui.button(t("sh.always")).clicked() {
                        self.control.answer(name, true, true);
                    }
                    if ui.button(RichText::new(t("sh.deny")).color(theme::ROJO)).clicked() {
                        self.control.answer(name, false, false);
                    }
                });
            });
        }
        if self.history {
            let mut open = true;
            egui::Window::new(t("sh.history")).id(egui::Id::unique("agent-history")).open(&mut open).default_width(460.0).show(ctx, |ui| {
                let h = self.control.history();
                if h.is_empty() {
                    ui.label(t("sh.empty"));
                }
                egui::ScrollArea::vertical().max_height(360.0).stick_to_bottom(true).show(ui, |ui| {
                    for e in &h {
                        let ago = e.at.elapsed().unwrap_or_default().as_secs();
                        let ago = if ago < 60 { format!("{ago} s") } else { format!("{} min", ago / 60) };
                        let (who, col): (&str, Color32) = if e.agent.is_empty() { (t("sh.you"), theme::VERDE) } else { (&e.agent, theme::MAGENTA) };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(tf!("sh.ago", ago)).color(theme::GRIS));
                            ui.label(RichText::new(who).color(col));
                            ui.label(&e.what);
                        });
                    }
                });
            });
            self.history = open;
        }
    }
}
