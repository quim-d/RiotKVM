//! Control compartido con los agentes (CLI, MCP...): quién manda, permisos, modo privado e historial.
//!
//! La ventana es la única dueña del dongle y de la capturadora; los agentes entran por el socket local (`riotkvm_core::hub`).

use crate::i18n::t;
use crate::icons::Icon;
use crate::{kit, theme, tf};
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
        let mut s = Share { control: control.clone(), server: None, error: None };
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

    /// Permiso sin preguntar para el agente del terminal integrado (si la persona lo ha pedido), solo en esta sesión.
    pub fn allow_quietly(&self, name: &str) {
        if self.control.asking().iter().any(|n| n == name) {
            self.control.answer(name, true, false);
        }
    }

    /// ¿Se comparte con agentes? (sin servidor no hay pestaña ni cajón del agente).
    pub fn enabled(&self) -> bool {
        self.server.is_some()
    }

    /// Turno para la pestaña del vídeo. `None` si no hay agente ni se le ha quitado el control.
    pub fn turn(&self) -> Option<Turn> {
        let (holder, agent) = (self.control.holder(), self.control.active_agent());
        if self.server.is_none() || (agent.is_none() && holder == Holder::Agent) {
            return None;
        }
        Some(match holder {
            Holder::Agent => Turn::Agent { name: agent.unwrap_or_default(), last: self.control.history().iter().rev().find(|h| !h.agent.is_empty()).map(|h| h.what.clone()) },
            Holder::Human(why) => Turn::You { stopped: why == Why::Stopped, private: self.control.private() },
        })
    }

    /// «Parar agente»: suelta todo y descarta lo pendiente.
    pub fn stop(&self) -> Act {
        self.control.take(Why::Stopped);
        Act::Release
    }

    /// «Tomar control»: el agente queda en pausa.
    pub fn take(&self) -> Act {
        self.control.take(Why::Button);
        Act::Release
    }

    /// «Devolver a …»: el agente puede volver a teclear y ver la pantalla.
    pub fn give_back(&self) -> Act {
        self.control.give_back();
        Act::Uncapture
    }

    /// Contenido del cajón «Agente»: modo privado, historial y permisos.
    /// Devuelve `true` si se pide ir a Ajustes › Terminal (conectar un agente).
    pub fn body(&mut self, ui: &mut egui::Ui) -> bool {
        let k = theme::tk();
        if self.server.is_none() {
            ui.label(RichText::new(self.error.clone().unwrap_or_else(|| t("sh.off").into())).color(k.dim));
            return false;
        }
        let mut to_setup = false;
        let private = self.control.private();
        if kit::option_card(ui, private, k.accent, t("sh.private"), t("sh.private_tip"), |ui| {
            let mut p = private;
            ui.checkbox(&mut p, "");
        })
        .clicked()
        {
            self.control.set_private(!private);
        }
        kit::section(ui, t("sh.history"));
        let h = self.control.history();
        if h.is_empty() {
            // vacío: cómo conectar uno, con el botón que lleva a hacerlo
            ui.label(RichText::new(t("sh.empty")).color(k.ink));
            ui.label(RichText::new(t("sh.how")).color(k.dim));
            ui.add_space(6.0);
            if kit::Btn::new(t("sh.setup")).icon(Icon::Terminal).show(ui).clicked() {
                to_setup = true;
            }
            ui.add_space(6.0);
        }
        egui::ScrollArea::vertical().id_salt("agent-history").max_height(420.0).stick_to_bottom(true).show(ui, |ui| {
            for e in &h {
                let ago = e.at.elapsed().unwrap_or_default().as_secs();
                let ago = if ago < 60 { format!("{ago} s") } else { format!("{} min", ago / 60) };
                let (who, col): (&str, Color32) = if e.agent.is_empty() { (t("sh.you"), k.ok) } else { (&e.agent, k.agent) };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(tf!("sh.ago", ago)).color(k.dim).size(12.0));
                    ui.label(RichText::new(who).font(theme::bold(13.0)).color(col));
                    ui.label(&e.what);
                });
                ui.separator();
            }
        });
        ui.add_space(6.0);
        if kit::tip(kit::Btn::danger(t("sh.forget")).show(ui), t("sh.forget"), t("sh.forget_tip"), &[], "").clicked() {
            self.control.forget_permissions();
        }
        to_setup
    }

    /// Petición de permiso de un agente (diálogo centrado).
    pub fn windows(&mut self, ctx: &egui::Context) {
        let k = theme::tk();
        if let Some(name) = self.control.asking().first() {
            egui::Window::new(t("sh.ask_title")).id(egui::Id::unique("agent-ask")).title_bar(false).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO).show(ctx, |ui| {
                ui.set_width(500.0);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    kit::warn_badge(ui, t("sh.ask_badge"));
                    ui.label(RichText::new(tf!("sh.ask", name)).font(theme::bold(16.0)).color(theme::warn()));
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(t("sh.ask_what"));
                    kit::keycaps(ui, &["Ctrl", "Shift", "F11"], k.ink);
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if kit::Btn::primary(t("sh.allow")).show(ui).clicked() {
                        self.control.answer(name, true, false);
                    }
                    if kit::Btn::new(t("sh.always")).show(ui).clicked() {
                        self.control.answer(name, true, true);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if kit::Btn::danger(t("sh.deny")).show(ui).clicked() {
                            self.control.answer(name, false, false);
                        }
                    });
                });
                ui.add_space(4.0);
            });
        }
    }
}

/// Quién manda, para la pestaña del vídeo.
pub enum Turn {
    Agent { name: String, last: Option<String> },
    You { stopped: bool, private: bool },
}
