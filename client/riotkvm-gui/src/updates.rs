//! Avisos de versión: cliente nuevo (con «Actualizar y reiniciar» en macOS) y firmware nuevo para el dongle.
//!
//! Se mira la última release de GitHub al abrir y cada 6 h (se puede apagar en Ajustes › Info). Con un cliente nuevo
//! sale un aviso en la barra; con un firmware más nuevo que el del dongle conectado, otro que lleva a Tools.

use crate::i18n::t;
use crate::{kit, tf, theme};
use eframe::egui;
use riotkvm_core::FwVersion;
use riotkvm_flash::release::Availability;
use riotkvm_flash::update::{self, Latest};
use riotkvm_flash::{Cancel, Progress, Reporter};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const FILE: &str = "updates.txt";
const EVERY: Duration = Duration::from_secs(6 * 3600);

enum Msg {
    Checked(Result<Latest, String>),
    Progress(String),
    Installed(Result<std::path::PathBuf, String>),
}

struct ChanRep(Sender<Msg>, egui::Context);

impl Reporter for ChanRep {
    fn progress(&self, p: Progress) {
        let pct = if p.total > 0 { format!(" {:.0} %", p.done as f64 * 100.0 / p.total as f64) } else { String::new() };
        let _ = self.0.send(Msg::Progress(format!("{}{pct}", p.stage)));
        self.1.request_repaint();
    }
    fn log(&self, line: &str) {
        let _ = self.0.send(Msg::Progress(line.to_string()));
        self.1.request_repaint();
    }
}

pub struct Updates {
    /// Buscar solo al abrir y cada 6 h.
    pub auto: bool,
    pub latest: Option<Result<Latest, String>>,
    checking: bool,
    last: Option<Instant>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    installing: Option<String>,
    install_err: Option<String>,
    cancel: Option<Cancel>,
}

impl Updates {
    pub fn new() -> Updates {
        let (tx, rx) = channel();
        // pruebas/capturas: sin red
        let auto = riotkvm_core::config::env("NO_UPDATE_CHECK").is_none() && riotkvm_core::config::load(FILE).map(|s| s.trim() != "0").unwrap_or(true);
        Updates { auto, latest: None, checking: false, last: None, tx, rx, installing: None, install_err: None, cancel: None }
    }

    pub fn check_now(&mut self, ctx: &egui::Context) {
        if self.checking {
            return;
        }
        self.checking = true;
        self.last = Some(Instant::now());
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = update::check(update::current()).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Checked(r));
            ctx.request_repaint();
        });
    }

    pub fn tick(&mut self, ctx: &egui::Context) {
        if self.auto && !self.checking && self.last.is_none_or(|l| l.elapsed() >= EVERY) {
            self.check_now(ctx);
        }
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Checked(r) => {
                    self.checking = false;
                    self.latest = Some(r);
                }
                Msg::Progress(p) => self.installing = Some(p),
                Msg::Installed(Ok(bundle)) => {
                    update::relaunch(&bundle);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Msg::Installed(Err(e)) => {
                    self.installing = None;
                    self.install_err = Some(e);
                }
            }
        }
    }

    pub fn offer(&self) -> Option<&update::ClientOffer> {
        self.latest.as_ref()?.as_ref().ok()?.offer.as_ref()
    }

    /// Versión de cliente nuevo para el aviso de la barra.
    pub fn client_notice(&self) -> Option<FwVersion> {
        self.offer().map(|o| o.version)
    }

    /// Firmware publicado más nuevo que el del dongle conectado.
    pub fn firmware_notice(&self, installed: Option<FwVersion>) -> Option<FwVersion> {
        let cur = installed?;
        match &self.latest.as_ref()?.as_ref().ok()?.firmware {
            Availability::Offer(o) if o.version > cur => Some(o.version),
            _ => None,
        }
    }

    pub fn busy(&self) -> bool {
        self.installing.is_some()
    }

    fn install(&mut self, ctx: &egui::Context) {
        let (Some(o), Some(bundle)) = (self.offer().cloned(), update::running_bundle()) else { return };
        let cancel = Cancel::new();
        self.cancel = Some(cancel.clone());
        self.install_err = None;
        self.installing = Some(t("up.starting").into());
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let rep = ChanRep(tx.clone(), ctx.clone());
            let r = update::install_macos(&o, &bundle, &rep, &cancel).map(|_| bundle).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Installed(r));
            ctx.request_repaint();
        });
    }

    /// Sección de Ajustes › Info.
    pub fn ui(&mut self, ui: &mut egui::Ui, fw: Option<FwVersion>) {
        let k = theme::tk();
        let ctx = ui.ctx().clone();
        kit::section(ui, t("up.title"));
        ui.label(tf!("up.current", update::current()));
        match &self.latest {
            _ if self.checking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(t("up.checking"));
                });
            }
            None => {
                ui.label(egui::RichText::new(t("up.never")).color(k.dim));
            }
            Some(Err(e)) => {
                ui.label(egui::RichText::new(tf!("up.failed", e)).color(k.err));
            }
            Some(Ok(l)) => match &l.offer {
                None => {
                    ui.label(egui::RichText::new(tf!("up.uptodate", l.tag)).color(k.ok));
                }
                Some(o) => {
                    ui.label(egui::RichText::new(tf!("up.available", o.version)).font(theme::bold(13.0)).color(k.accent));
                    if let Some(p) = &self.installing {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.add(egui::Label::new(egui::RichText::new(p).size(12.0)).truncate());
                        });
                        if ui.small_button(t("w.cancel")).clicked() {
                            if let Some(c) = &self.cancel {
                                c.cancel();
                            }
                        }
                    } else if update::can_self_update(o) {
                        let r = kit::Btn::primary(t("up.install")).show(ui);
                        if kit::tip(r, t("up.install"), t("up.install_d"), &[], "").clicked() {
                            self.install(&ctx);
                        }
                    } else {
                        let why = if o.asset.is_none() {
                            t("up.no_asset")
                        } else if o.sha256.is_none() {
                            t("up.no_sha")
                        } else {
                            t("up.manual")
                        };
                        ui.label(egui::RichText::new(why).size(12.0).color(k.dim));
                        if kit::Btn::new(t("up.open")).small().show(ui).clicked() {
                            update::open_url(&o.page);
                        }
                    }
                    if let Some(e) = &self.install_err {
                        ui.label(egui::RichText::new(tf!("up.install_failed", e)).size(12.0).color(k.err));
                    }
                }
            },
        }
        // firmware del dongle
        if let Some(Ok(l)) = &self.latest {
            let line = match (&l.firmware, fw) {
                (Availability::Offer(o), Some(cur)) if o.version > cur => Some((tf!("up.fw_new", o.version, cur), k.accent)),
                (Availability::Offer(o), Some(_)) => Some((tf!("up.fw_ok", o.version), k.ok)),
                (Availability::Offer(o), None) => Some((tf!("up.fw_unknown", o.version), k.dim)),
                (Availability::None { .. }, _) => Some((t("up.fw_none").to_string(), k.dim)),
            };
            if let Some((s, c)) = line {
                ui.label(egui::RichText::new(s).size(12.5).color(c));
            }
        }
        ui.horizontal(|ui| {
            if kit::Btn::new(t("up.check")).small().enabled(!self.checking && !self.busy()).show(ui).clicked() {
                self.check_now(&ctx);
            }
            if ui.checkbox(&mut self.auto, t("up.auto")).changed() {
                riotkvm_core::config::save(FILE, if self.auto { "1" } else { "0" });
            }
        });
        ui.add_space(6.0);
    }
}
