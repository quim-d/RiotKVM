//! Pestaña «Dongles» del cajón Dongle (docs/PROPIEDAD.md): lo que se ve por Bluetooth con su estado y acciones
//! (Conectar, Emparejar, Olvidar), y los propietarios del dongle conectado («Quitar», «Liberar este dongle»).
//!
//! La elección del dongle va por [`BleCtl`] (la comparte el hilo BLE); leer y quitar propietarios va por la sesión
//! (`Cmd::Owners`, `Cmd::ForgetOwner`), que `app.rs` recoge con [`DonglesTab::take_cmds`].

use crate::i18n::t;
use crate::{kit, theme, tf};
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Sense, Vec2};
use riotkvm_core::dongles::{self, Standing, Store};
use riotkvm_core::sec::{self, Owner};
use riotkvm_core::session::Cmd;
use riotkvm_core::transport::ble::{BleCtl, Seen};
use riotkvm_core::transport::select::{self, Choice};
use riotkvm_core::transport::SecInfo;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Cada cuánto se vuelve a escanear mientras la pestaña está a la vista.
const RESCAN: Duration = Duration::from_secs(6);
/// Cuánto vale la copia del almacén de emparejados: releer `dongles.json` en cada cuadro (60/s con vídeo) es
/// leer y parsear el fichero sin necesidad; otro proceso que empareje se ve en como mucho este tiempo.
const STORE_TTL: Duration = Duration::from_secs(1);

pub struct DonglesTab {
    ctl: Option<Arc<BleCtl>>,
    choice: Choice,
    seen: Option<Result<Vec<Seen>, String>>,
    scan_rx: Option<Receiver<Result<Vec<Seen>, String>>>,
    last_scan: Option<Instant>,
    sec: Option<SecInfo>,
    owners: Option<Result<Vec<Owner>, String>>,
    owners_asked: bool,
    /// Pide confirmación antes de quitarle el dongle a otro equipo.
    confirm_take: Option<String>,
    confirm_free: bool,
    cmds: Vec<Cmd>,
    /// Copia del almacén de emparejados y cuándo se leyó (ver [`STORE_TTL`]).
    store: Option<(Instant, Store)>,
    /// Algo de este cuadro lo ha cambiado (olvidar): releerlo en el siguiente.
    store_stale: bool,
}

impl Default for DonglesTab {
    fn default() -> Self {
        DonglesTab { ctl: None, choice: Choice::Mock, seen: None, scan_rx: None, last_scan: None, sec: None, owners: None, owners_asked: false, confirm_take: None, confirm_free: false, cmds: Vec::new(), store: None, store_stale: false }
    }
}

impl DonglesTab {
    pub fn set_ble(&mut self, ctl: Option<Arc<BleCtl>>, choice: Choice) {
        self.ctl = ctl;
        self.choice = choice;
    }

    pub fn on_security(&mut self, i: SecInfo) {
        self.sec = Some(i);
        self.owners = None;
        self.owners_asked = false;
        self.last_scan = None; // el estado de la lista cambia: escanear ya
        self.store = None;
    }

    pub fn on_link(&mut self, connected: bool) {
        if !connected {
            self.sec = None;
            self.owners = None;
            self.owners_asked = false;
            self.confirm_free = false;
        }
    }

    pub fn on_paired(&mut self, _r: Result<String, String>) {
        self.last_scan = None;
        self.store = None;
    }

    pub fn on_owners(&mut self, r: Result<Vec<Owner>, String>) {
        self.owners = Some(r);
    }

    pub fn take_cmds(&mut self) -> Vec<Cmd> {
        std::mem::take(&mut self.cmds)
    }

    fn scan(&mut self, ctx: &egui::Context) {
        let Some(ctl) = self.ctl.clone() else { return };
        if self.scan_rx.is_some() || self.last_scan.is_some_and(|t| t.elapsed() < RESCAN) {
            return;
        }
        self.last_scan = Some(Instant::now());
        let (tx, rx) = channel();
        self.scan_rx = Some(rx);
        let (choice, ctx) = (self.choice.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = select::scan_dongles(&choice, &ctl, Duration::from_millis(2500)).map_err(|e| e.message().to_string());
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, dongle_name: Option<&str>) {
        let k = theme::tk();
        let Some(ctl) = self.ctl.clone() else {
            ui.colored_label(k.dim, t("dg.no_ble"));
            return;
        };
        if let Some(rx) = &self.scan_rx {
            if let Ok(r) = rx.try_recv() {
                self.seen = Some(r);
                self.scan_rx = None;
            }
        }
        self.scan(ctx);
        ctx.request_repaint_after(RESCAN);
        let (read_at, store) = match self.store.take() {
            Some((at, s)) if at.elapsed() < STORE_TTL => (at, s),
            _ => {
                let mut s = ctl.keyring.lock().unwrap();
                s.reload();
                (Instant::now(), s.clone())
            }
        };
        let connected = self.sec.as_ref().and_then(|s| s.dongle_id.as_deref()).and_then(sec::parse_id);

        // emparejamiento pedido y aún sin resultado
        if ctl.prefs().pair.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(t("dg.pairing")).color(k.ink));
            });
            if kit::Btn::new(t("w.cancel")).small().show(ui).clicked() {
                ctl.auto();
            }
            ui.add_space(6.0);
        }

        kit::section(ui, t("dg.near"));
        let rows: Vec<Seen> = match &self.seen {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.colored_label(k.dim, t("dg.searching"));
                });
                Vec::new()
            }
            Some(Err(e)) => {
                ui.colored_label(k.err, e);
                Vec::new()
            }
            Some(Ok(v)) => v.iter().filter(|s| s.ours).cloned().collect(),
        };
        if matches!(&self.seen, Some(Ok(_))) && rows.is_empty() {
            ui.colored_label(k.dim, t("dg.none"));
        }
        for d in &rows {
            let st = dongles::standing(d.adv.as_ref(), &store, connected.as_ref());
            let id = d.adv.map(|a| sec::hex(&a.dongle_id));
            let name = match (&id, st) {
                (_, Standing::Connected) => dongle_name.map(String::from).or_else(|| id.as_deref().and_then(|i| store.get(i)).map(|e| e.name.clone())),
                (Some(i), _) => store.get(i).map(|e| e.name.clone()),
                _ => None,
            }
            .or_else(|| d.name.clone())
            .unwrap_or_else(|| "RiotKVM".into());
            self.row(ui, &ctl, d, &name, id.as_deref(), st);
        }
        // emparejados que no se ven
        let unseen: Vec<_> = store.list().into_iter().filter(|(id, _)| !rows.iter().any(|d| d.adv.is_some_and(|a| sec::hex(&a.dongle_id) == *id))).collect();
        if matches!(&self.seen, Some(Ok(_))) && !unseen.is_empty() {
            kit::section(ui, t("dg.paired_unseen"));
            for (id, e) in unseen {
                card(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(RichText::new(&e.name).font(theme::bold(13.0)).color(k.ink));
                        ui.label(RichText::new(&id).font(theme::mono(11.0)).color(k.dim));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if kit::tip(kit::Btn::new(t("dg.forget")).small().show(ui), t("dg.forget"), t("dg.forget_tip"), &[], "").clicked() {
                            let _ = ctl.keyring.lock().unwrap().forget(&id);
                            self.store_stale = true;
                        }
                    });
                });
            }
        }
        ui.add_space(4.0);
        ui.label(RichText::new(t("dg.boot_help")).small().color(k.dim));
        ui.add_space(8.0);
        self.owners_ui(ui, &ctl, dongle_name);
        if !std::mem::take(&mut self.store_stale) {
            self.store = Some((read_at, store));
        }
    }

    fn row(&mut self, ui: &mut egui::Ui, ctl: &BleCtl, d: &Seen, name: &str, id: Option<&str>, st: Standing) {
        let k = theme::tk();
        let (label, color) = match st {
            Standing::Connected => (t("dg.st_connected"), k.ok),
            Standing::Mine => (t("dg.st_mine"), k.accent),
            Standing::InUse => (t("dg.st_in_use"), theme::warn()),
            Standing::Pairing => (t("dg.st_pairing"), k.accent),
            Standing::Foreign => (t("dg.st_foreign"), k.dim),
            Standing::Legacy => (t("dg.st_legacy"), theme::warn()),
        };
        let selected = st == Standing::Connected;
        card_sel(ui, selected, |ui| {
            signal(ui, d.rssi, if selected { k.accent } else { k.ink });
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(name).font(theme::bold(13.0)).color(k.ink));
                    ui.label(RichText::new(label).font(theme::bold(11.0)).color(color));
                });
                let sub = match st {
                    Standing::Foreign => t("dg.boot_foreign").to_string(),
                    Standing::Legacy => t("dg.legacy_d").to_string(),
                    _ => format!("{}{}", id.unwrap_or(""), d.rssi.map(|r| format!(" · {r} dBm")).unwrap_or_default()),
                };
                ui.label(RichText::new(sub).size(11.5).color(k.dim));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let Some(id) = id else { return };
                match st {
                    Standing::Mine | Standing::InUse => {
                        if kit::tip(kit::Btn::new(t("dg.forget")).small().show(ui), t("dg.forget"), t("dg.forget_tip"), &[], "").clicked() {
                            let _ = ctl.keyring.lock().unwrap().forget(id);
                            self.store_stale = true;
                        }
                        if kit::Btn::primary(t("dg.connect")).small().show(ui).clicked() {
                            if st == Standing::InUse {
                                self.confirm_take = Some(id.to_string());
                            } else {
                                ctl.connect_to(id, false);
                            }
                        }
                    }
                    Standing::Pairing => {
                        if kit::Btn::primary(t("dg.pair")).small().show(ui).clicked() {
                            ctl.pair(id);
                        }
                    }
                    _ => {}
                }
            });
        });
        // quitarle el dongle a otro equipo: siempre con confirmación
        if self.confirm_take.as_deref() == Some(id.unwrap_or("-")) {
            ui.colored_label(theme::warn(), t("dg.take_q"));
            ui.label(RichText::new(t("dg.take_d")).size(12.0).color(k.dim));
            ui.horizontal(|ui| {
                if kit::Btn::danger(t("dg.take_yes")).small().show(ui).clicked() {
                    ctl.connect_to(id.unwrap(), true);
                    self.confirm_take = None;
                }
                if kit::Btn::new(t("tl.no")).small().show(ui).clicked() {
                    self.confirm_take = None;
                }
            });
            ui.add_space(4.0);
        }
    }

    fn owners_ui(&mut self, ui: &mut egui::Ui, ctl: &BleCtl, dongle_name: Option<&str>) {
        let k = theme::tk();
        let Some(s) = self.sec.clone() else {
            ui.colored_label(k.dim, t("dg.offline"));
            return;
        };
        if !s.secure {
            ui.colored_label(theme::warn(), t("dg.insecure"));
            return;
        }
        let name = dongle_name.unwrap_or("RiotKVM");
        kit::section(ui, &tf!("dg.owners", name));
        ui.label(RichText::new(t("dg.secure")).size(11.5).color(k.ok));
        if !self.owners_asked {
            self.owners_asked = true;
            self.cmds.push(Cmd::Owners);
        }
        let me = sec::hex(&ctl.keyring.lock().unwrap().client_id);
        match &self.owners {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.colored_label(k.dim, t("dg.owners_loading"));
                });
            }
            Some(Err(e)) => {
                ui.colored_label(k.err, tf!("dg.owners_err", e));
            }
            Some(Ok(list)) => {
                for o in list.clone() {
                    let mine = o.client_id == me;
                    card(ui, |ui| {
                        ui.label(RichText::new(format!("{}", o.slot + 1)).font(theme::mono(12.0)).color(k.dim));
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&o.name).font(theme::bold(13.0)).color(k.ink));
                                if mine {
                                    ui.label(RichText::new(t("dg.this_pc")).font(theme::bold(11.0)).color(k.accent));
                                }
                            });
                            ui.label(RichText::new(&o.client_id).font(theme::mono(11.0)).color(k.dim));
                        });
                        if !mine {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if kit::Btn::new(t("dg.remove")).small().show(ui).clicked() {
                                    self.owners = None;
                                    self.cmds.push(Cmd::ForgetOwner(o.slot));
                                }
                            });
                        }
                    });
                }
            }
        }
        ui.add_space(6.0);
        if !self.confirm_free {
            if kit::Btn::danger(t("dg.free")).small().show(ui).clicked() {
                self.confirm_free = true;
            }
        } else {
            ui.colored_label(theme::warn(), t("dg.free_q"));
            ui.horizontal(|ui| {
                if kit::Btn::danger(t("dg.free_yes")).small().show(ui).clicked() {
                    self.confirm_free = false;
                    self.cmds.push(Cmd::ForgetOwner(0xFF));
                    if let Some(id) = &s.dongle_id {
                        let _ = ctl.keyring.lock().unwrap().forget(id);
                        self.store_stale = true;
                    }
                    ctl.auto();
                }
                if kit::Btn::new(t("tl.no")).small().show(ui).clicked() {
                    self.confirm_free = false;
                }
            });
        }
    }
}

/// Fila con borde (como las tarjetas de opciones de `kit`), sin selección.
fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    card_sel(ui, false, add)
}

fn card_sel(ui: &mut egui::Ui, selected: bool, add: impl FnOnce(&mut egui::Ui)) {
    let k = theme::tk();
    egui::Frame::new()
        .fill(if selected { theme::tint(k.accent) } else { Color32::TRANSPARENT })
        .stroke(egui::Stroke::new(1.0, if selected { k.accent } else { k.line }))
        .corner_radius(CornerRadius::same(k.r))
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(add);
        });
    ui.add_space(4.0);
}

/// Barras de señal (4) según el RSSI.
fn signal(ui: &mut egui::Ui, rssi: Option<i16>, color: Color32) {
    let k = theme::tk();
    let n = match rssi {
        Some(r) if r >= -55 => 4,
        Some(r) if r >= -67 => 3,
        Some(r) if r >= -78 => 2,
        Some(_) => 1,
        None => 0,
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(20.0, 18.0), Sense::hover());
    for i in 0..4 {
        let h = 5.0 + 3.5 * i as f32;
        let r = Rect::from_min_max(Pos2::new(rect.min.x + i as f32 * 5.0, rect.max.y - h), Pos2::new(rect.min.x + i as f32 * 5.0 + 3.0, rect.max.y));
        let cr = CornerRadius::same(if k.hacker { 0 } else { 1 });
        ui.painter().rect_filled(r, cr, if i < n { color } else { k.off });
    }
    if let Some(r) = rssi {
        resp.on_hover_text(format!("{r} dBm"));
    }
}
