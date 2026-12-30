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
/// «Empezar en modo privado» (1/0), en el directorio de estado.
const START_PRIVATE: &str = "private.txt";

pub struct Share {
    control: Arc<Control>,
    /// `None` = no se comparte (mock, otro proceso ya lo hace o el socket falló).
    server: Option<Server>,
    pub error: Option<String>,
    /// Empezar cada sesión en modo privado.
    pub start_private: bool,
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
        let start_private = riotkvm_core::config::load(START_PRIVATE).is_some_and(|v| v.trim() == "1");
        let mut s = Share { control: control.clone(), server: None, error: None, start_private };
        if enabled {
            match hub::serve(None, Arc::new(SessionHost::new(tx, control.clone())), Arc::new(TapScreen { tap }), control) {
                Ok(Some(srv)) => {
                    s.server = Some(srv);
                    if start_private {
                        s.control.set_private(true);
                    }
                }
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

    /// ¿Hay un agente conectado (o que ha actuado hace poco)? Solo entonces sale el botón del modo privado.
    pub fn agent_here(&self) -> bool {
        self.server.is_some() && self.control.active_agent().is_some()
    }

    pub fn private(&self) -> bool {
        self.control.private()
    }

    pub fn set_private(&self, on: bool) {
        self.control.set_private(on);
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

    /// Ajustes › Agentes: el MCP en Claude Code y Codex, modo privado, permisos e historial.
    /// Devuelve `true` si se pide abrir el terminal (conectar un agente).
    pub fn settings_ui(&mut self, ui: &mut egui::Ui, term: &mut crate::termpanel::TermPanel) -> bool {
        let k = theme::tk();
        let mut to_term = false;
        term.mcp_rows(ui);
        ui.add_space(10.0);
        kit::section(ui, t("sh.private_title"));
        if self.server.is_none() {
            ui.label(RichText::new(self.error.clone().unwrap_or_else(|| t("sh.off").into())).color(k.dim));
        } else {
            let private = self.control.private();
            if kit::option_card(ui, private, k.warn_fill, t("sh.private_now"), t("sh.private_tip"), |ui| {
                crate::icons::show(ui, Icon::Private, 18.0, if private { theme::warn() } else { k.dim });
            })
            .clicked()
            {
                self.control.set_private(!private);
            }
        }
        if ui.checkbox(&mut self.start_private, t("sh.start_private")).changed() {
            riotkvm_core::config::save(START_PRIVATE, if self.start_private { "1" } else { "0" });
        }
        ui.label(RichText::new(t("sh.start_private_d")).size(12.0).color(k.dim));
        ui.add_space(10.0);
        kit::section(ui, t("sh.perm_title"));
        term.trust_ui(ui);
        ui.add_space(4.0);
        if kit::tip(kit::Btn::danger(t("sh.forget")).small().show(ui), t("sh.forget"), t("sh.forget_tip"), &[], "").clicked() {
            self.control.forget_permissions();
        }
        if self.server.is_none() {
            return false;
        }
        ui.add_space(10.0);
        kit::section(ui, t("sh.history"));
        let h = self.control.history();
        if h.is_empty() {
            // vacío: cómo conectar uno, con el botón que lleva a hacerlo
            ui.label(RichText::new(t("sh.empty")).color(k.ink));
            ui.label(RichText::new(t("sh.how")).color(k.dim));
            ui.add_space(6.0);
            if kit::Btn::new(t("sh.setup")).icon(Icon::Terminal).show(ui).clicked() {
                to_term = true;
            }
        }
        for e in h.iter().rev().take(60) {
            let ago = e.at.elapsed().unwrap_or_default().as_secs();
            let ago = if ago < 60 { format!("{ago} s") } else { format!("{} min", ago / 60) };
            let (who, col): (&str, Color32) = if e.agent.is_empty() { (t("sh.you"), k.ok) } else { (&e.agent, k.agent) };
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(tf!("sh.ago", ago)).color(k.dim).size(12.0));
                ui.label(RichText::new(who).font(theme::bold(13.0)).color(col));
                ui.label(&e.what);
            });
        }
        to_term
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
