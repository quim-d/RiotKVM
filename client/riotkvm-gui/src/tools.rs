//! Ventana «Herramientas»: nombre y firmware del dongle, y preparar una microSD con Ventoy.
//!
//! El nombre va por la sesión (BLE o serie): `app.rs` le pasa `Event::Name`/enlace con [`Tools::on_name`] /
//! [`Tools::on_link`] y recoge lo que el usuario guarda con [`Tools::take_rename`] (lo manda como `Cmd::SetName`).
//!
//! Toda la lógica está en `riotkvm-flash`; aquí solo la UI. Cada trabajo largo corre en un hilo propio y manda
//! mensajes por canal (mismo patrón que la enumeración de cámaras de `app.rs`); la UI se repinta al recibirlos.
//! La cancelación es la de `riotkvm_flash::Cancel`: solo surte efecto ANTES de empezar a escribir.

use crate::i18n::t;
use crate::icons::{self, Icon};
use crate::{kit, theme, tf};
use riotkvm_flash::disks::{self, Disk};
use riotkvm_flash::flash::{self, FlashOptions, ImageKind, Installed, Outcome};
use riotkvm_flash::release::{self, Availability, FirmwareOffer};
use riotkvm_flash::usb::{self, Port};
use riotkvm_flash::{ventoy, Cancel, Progress, Reporter};
use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Dongles,
    Firmware,
    Sd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum FwSource {
    #[default]
    Release,
    File,
}

enum Msg {
    FwInfo(Installed, Result<Availability, String>),
    Ports(Vec<Port>),
    Disks(Result<Vec<Disk>, String>),
    Progress(Progress),
    Log(String),
    /// Fin del trabajo: Ok(resumen) o Err(motivo).
    Done(Result<String, String>),
}

struct ChanRep {
    tx: Sender<Msg>,
    ctx: egui::Context,
}

impl Reporter for ChanRep {
    fn progress(&self, p: Progress) {
        let _ = self.tx.send(Msg::Progress(p));
        self.ctx.request_repaint();
    }
    fn log(&self, line: &str) {
        let _ = self.tx.send(Msg::Log(line.to_string()));
        self.ctx.request_repaint();
    }
}

struct Job {
    label: String,
    cancel: Cancel,
    progress: Option<Progress>,
    /// Ya está escribiendo: cancelar no surtiría efecto.
    writing: bool,
}

/// Nombre del dongle según la sesión.
#[derive(Debug, Clone, Default, PartialEq)]
enum DongleName {
    /// Sin enlace o aún sin leer.
    #[default]
    Unknown,
    /// Firmware anterior a 1.3.0.
    Unsupported,
    Known(String),
}

#[derive(Default)]
pub struct Tools {
    pub open: bool,
    env_checked: bool,
    tab: Tab,
    dongles: crate::dongles::DonglesTab,
    tx: Option<Sender<Msg>>,
    rx: Option<Receiver<Msg>>,
    // nombre del dongle
    name: DongleName,
    name_edit: String,
    rename: Option<String>,
    // firmware
    checking: bool,
    installed: Option<Installed>,
    avail: Option<Result<Availability, String>>,
    source: FwSource,
    file: String,
    allow_downgrade: bool,
    dry_run: bool,
    ports: Vec<Port>,
    port: Option<String>,
    confirm_flash: bool,
    // sd
    disks: Option<Result<Vec<Disk>, String>>,
    disk_sel: Option<String>,
    confirm_text: String,
    // trabajo en curso y resultado
    job: Option<Job>,
    result: Option<Result<String, String>>,
    log: Vec<String>,
}

impl Tools {
    /// Nombre leído o recién puesto (`Event::Name`); `None` = el firmware no admite renombrar.
    pub fn on_name(&mut self, n: Option<String>) {
        if let Some(v) = &n {
            self.name_edit = v.clone();
        }
        self.name = n.map(DongleName::Known).unwrap_or(DongleName::Unsupported);
    }

    /// Cambio de enlace: sin conexión el nombre deja de ser conocido.
    pub fn on_link(&mut self, connected: bool) {
        if !connected {
            self.name = DongleName::Unknown;
        }
        self.dongles.on_link(connected);
    }

    /// Control del dongle BLE para la pestaña Dongles (`None` = serie o mock).
    pub fn set_ble(&mut self, ctl: Option<std::sync::Arc<riotkvm_core::transport::ble::BleCtl>>, choice: riotkvm_core::transport::select::Choice) {
        self.dongles.set_ble(ctl, choice);
    }
    pub fn on_security(&mut self, i: riotkvm_core::transport::SecInfo) {
        self.dongles.on_security(i);
    }
    pub fn on_paired(&mut self, r: Result<String, String>) {
        self.dongles.on_paired(r);
    }
    pub fn on_owners(&mut self, r: Result<Vec<riotkvm_core::sec::Owner>, String>) {
        self.dongles.on_owners(r);
    }
    /// Órdenes para la sesión (leer o quitar propietarios).
    pub fn take_cmds(&mut self) -> Vec<riotkvm_core::session::Cmd> {
        self.dongles.take_cmds()
    }

    /// Nombre del dongle conectado, si se conoce (para la barra de estado).
    pub fn dongle_name(&self) -> Option<&str> {
        match &self.name {
            DongleName::Known(n) => Some(n),
            _ => None,
        }
    }

    /// Nombre que el usuario acaba de guardar (ya validado), para mandarlo como `Cmd::SetName`.
    pub fn take_rename(&mut self) -> Option<String> {
        self.rename.take()
    }

    fn ui_name(&mut self, ui: &mut egui::Ui) {
        kit::section(ui, t("tl.name"));
        match self.name.clone() {
            DongleName::Unknown => {
                ui.colored_label(theme::tk().dim, t("tl.name_offline"));
            }
            DongleName::Unsupported => {
                ui.colored_label(theme::tk().dim, t("tl.name_old_fw"));
            }
            DongleName::Known(cur) => {
                ui.horizontal(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut self.name_edit).char_limit(riotkvm_core::name::MAX_LEN).desired_width(160.0));
                    let v = riotkvm_core::name::validate(&self.name_edit);
                    let (changed, bad) = (v.as_ref().is_ok_and(|n| *n != cur), v.is_err());
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let b = kit::Btn::new(t("tl.name_save")).enabled(changed).show(ui);
                    if changed && (b.clicked() || enter) {
                        self.rename = v.ok();
                    }
                    if bad && !self.name_edit.trim().is_empty() {
                        ui.colored_label(theme::warn(), t("tl.name_rules"));
                    }
                });
            }
        }
        ui.add_space(4.0);
    }
    /// Un solo canal para todos los hilos (consultas y trabajos), creado la primera vez.
    fn chan(&mut self, ctx: &egui::Context) -> ChanRep {
        if self.tx.is_none() {
            let (tx, rx) = channel();
            self.tx = Some(tx);
            self.rx = Some(rx);
        }
        ChanRep { tx: self.tx.clone().unwrap(), ctx: ctx.clone() }
    }

    /// Versión instalada (por USB) y última publicada, en segundo plano.
    fn refresh_fw(&mut self, ctx: &egui::Context) {
        if self.job.is_some() {
            return;
        }
        self.checking = true;
        let rep = self.chan(ctx);
        std::thread::spawn(move || {
            let _ = rep.tx.send(Msg::Ports(usb::scan()));
            let inst = flash::detect_installed();
            let avail = release::check_latest().map_err(|e| e.to_string());
            let _ = rep.tx.send(Msg::FwInfo(inst, avail));
            rep.ctx.request_repaint();
        });
    }

    fn refresh_disks(&mut self, ctx: &egui::Context) {
        if self.job.is_some() {
            return;
        }
        let rep = self.chan(ctx);
        std::thread::spawn(move || {
            let _ = rep.tx.send(Msg::Disks(disks::list().map_err(|e| e.to_string())));
            rep.ctx.request_repaint();
        });
    }

    fn start(&mut self, ctx: &egui::Context, label: &str, work: impl FnOnce(&ChanRep, &Cancel) -> Result<String, String> + Send + 'static) {
        let rep = self.chan(ctx);
        let cancel = Cancel::new();
        self.job = Some(Job { label: label.into(), cancel: cancel.clone(), progress: None, writing: false });
        self.result = None;
        self.log.clear();
        std::thread::spawn(move || {
            let r = work(&rep, &cancel);
            let _ = rep.tx.send(Msg::Done(r));
            rep.ctx.request_repaint();
        });
    }

    fn drain(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.rx else { return };
        let mut done = None;
        while let Ok(m) = rx.try_recv() {
            match m {
                Msg::FwInfo(i, a) => {
                    self.installed = Some(i);
                    self.avail = Some(a);
                    self.checking = false;
                }
                Msg::Ports(p) => self.ports = p,
                Msg::Disks(d) => {
                    if let Ok(v) = &d {
                        let keep = self.disk_sel.as_ref().is_some_and(|s| v.iter().any(|x| &x.id == s && disks::safety(x).is_ok()));
                        if !keep {
                            self.disk_sel = disks::default_choice(v).map(|i| v[i].id.clone());
                            self.confirm_text.clear();
                        }
                    }
                    self.disks = Some(d);
                }
                Msg::Progress(p) => {
                    if let Some(j) = &mut self.job {
                        j.writing |= p.stage.starts_with("escribiendo") || p.stage.starts_with("formateando");
                        j.progress = Some(p);
                    }
                }
                Msg::Log(l) => self.log.push(l),
                Msg::Done(r) => done = Some(r),
            }
        }
        if let Some(r) = done {
            let was_sd = self.job.as_ref().is_some_and(|j| j.label.contains("Ventoy"));
            self.job = None;
            self.result = Some(r);
            self.confirm_flash = false;
            self.confirm_text.clear();
            if was_sd {
                self.refresh_disks(ctx);
            }
        }
    }

    /// Trabajo de fondo de cada cuadro (aunque el cajón esté cerrado): resultados, arrastrar un .bin, apertura por
    /// variable de entorno (pruebas/capturas: `RIOTKVM_GUI_TOOLS=fw|sd`).
    /// `term_open`: con el terminal abierto, lo que se arrastra es para él (sus rutas), no un firmware.
    pub fn tick(&mut self, ctx: &egui::Context, term_open: bool) {
        if !self.env_checked {
            self.env_checked = true;
            match riotkvm_core::config::env("GUI_TOOLS").as_deref() {
                Some("dongles") => {
                    self.open = true;
                    self.tab = Tab::Dongles;
                }
                Some("fw") => {
                    self.open = true;
                    self.tab = Tab::Firmware;
                }
                Some("sd") => {
                    self.open = true;
                    self.tab = Tab::Sd;
                    self.refresh_disks(ctx);
                }
                _ => {}
            }
        }
        self.drain(ctx);
        // arrastrar un .bin a la ventana lo elige como fichero propio (solo .bin: una imagen o un documento no es un firmware)
        let bin = |p: &std::path::Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("bin"));
        if let Some(p) = (!term_open).then(|| ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).find(|p| bin(p)))).flatten() {
            self.file = p.display().to_string();
            self.source = FwSource::File;
            self.tab = Tab::Firmware;
            self.open = true;
        }
    }

    /// Contenido del cajón «Tools».
    pub fn body(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if self.installed.is_none() && !self.checking && self.job.is_none() && self.tab != Tab::Dongles {
            self.refresh_fw(ctx);
        }
        // pestañas con subrayado (bloqueadas mientras hay un trabajo a medias)
        let busy = self.job.is_some();
        let sel = match self.tab {
            Tab::Dongles => 0,
            Tab::Firmware => 1,
            Tab::Sd => 2,
        };
        match kit::tabs(ui, &[t("tl.tab_dongles"), t("tl.tab_fw"), t("tl.tab_sd")], sel, !busy) {
            Some(0) => {
                self.tab = Tab::Dongles;
                self.result = None;
            }
            Some(1) => {
                self.tab = Tab::Firmware;
                self.result = None;
            }
            Some(_) => {
                self.tab = Tab::Sd;
                self.result = None;
                if self.disks.is_none() {
                    self.refresh_disks(ctx);
                }
            }
            None => {}
        }
        ui.add_space(10.0);
        egui::ScrollArea::vertical().id_salt("tools-body").auto_shrink([false, false]).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded).show(ui, |ui| {
            match self.tab {
                Tab::Dongles => {
                    let name = self.dongle_name().map(String::from);
                    self.ui_name(ui);
                    self.dongles.ui(ui, ctx, name.as_deref());
                }
                Tab::Firmware => self.ui_firmware(ui, ctx),
                Tab::Sd => self.ui_sd(ui, ctx),
            }
            self.ui_job(ui);
            ui.separator();
            crate::settings::repo_link(ui);
        });
    }

    /// Hay un flasheo o una SD a medias: el cajón no se cierra solo.
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn ui_job(&mut self, ui: &mut egui::Ui) {
        if let Some(j) = &self.job {
            ui.separator();
            ui.label(egui::RichText::new(&j.label).strong().color(theme::tk().ink));
            match &j.progress {
                Some(p) if p.total > 0 => {
                    ui.add(egui::ProgressBar::new(p.done as f32 / p.total as f32).text(format!("{} · {}", p.stage, pct(p))));
                }
                Some(p) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(&p.stage);
                    });
                }
                None => {
                    ui.spinner();
                }
            }
            if j.writing {
                ui.colored_label(theme::warn(), t("tl.writing"));
            } else if kit::Btn::new(t("w.cancel")).show(ui).clicked() {
                j.cancel.cancel();
            }
        }
        if let Some(r) = &self.result {
            ui.separator();
            match r {
                Ok(m) => ui.colored_label(theme::tk().ok, m),
                Err(e) => ui.colored_label(theme::tk().err, e),
            };
        }
        if !self.log.is_empty() {
            egui::CollapsingHeader::new(tf!("tl.details", self.log.len())).id_salt("tools-log").default_open(self.job.is_some()).show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(140.0).stick_to_bottom(true).show(ui, |ui| {
                    for l in &self.log {
                        ui.label(egui::RichText::new(l).small());
                    }
                });
            });
        }
    }

    fn offer(&self) -> Option<&FirmwareOffer> {
        match &self.avail {
            Some(Ok(Availability::Offer(o))) => Some(o),
            _ => None,
        }
    }

    fn ui_firmware(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let busy = self.job.is_some();
        // filas «etiqueta / valor» una debajo de otra: el valor se parte en líneas y nunca ensancha el cajón
        {
            // instalada y publicada juntas en una tarjeta, para compararlas de un vistazo
            kit::section(ui, t("tl.versions"));
            let k = theme::tk();
            egui::Frame::new().stroke(egui::Stroke::new(1.0, k.line)).corner_radius(egui::CornerRadius::same(k.r)).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::Grid::new("fw-versions").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(t("tl.installed")).color(k.dim)).wrap_mode(egui::TextWrapMode::Extend));
                    ui.label(match &self.installed {
                        Some(i) => i.describe(),
                        None if self.checking => t("tl.checking").into(),
                        None => "?".into(),
                    });
                    ui.end_row();
                    ui.add(egui::Label::new(egui::RichText::new(t("tl.published")).color(k.dim)).wrap_mode(egui::TextWrapMode::Extend));
                    match &self.avail {
                        None => ui.label(if self.checking { t("tl.querying") } else { "?" }),
                        Some(Err(e)) if e.to_string().ends_with("(404)") => ui.colored_label(k.dim, t("tl.no_release")),
                        Some(Err(e)) => ui.colored_label(k.err, tf!("tl.query_failed", e)),
                        Some(Ok(Availability::None { reason, .. })) => ui.colored_label(theme::warn(), reason),
                        Some(Ok(Availability::Offer(o))) => ui.label(format!("{} ({})", o.version, o.tag)).on_hover_text(format!("{} · SHA-256 {:?}", o.asset, o.sha_source)),
                    };
                    ui.end_row();
                });
                ui.add_space(4.0);
                if kit::Btn::new(t("tl.check_again")).icon(Icon::Refresh).small().enabled(!busy && !self.checking).show(ui).clicked() {
                    self.refresh_fw(ctx);
                }
            });
            ui.add_space(8.0);
        }
        ui.add_enabled_ui(!busy, |ui| {
            let k = theme::tk();
            kit::section(ui, t("tl.what"));
            for (src, icon, title, desc) in [(FwSource::Release, Icon::Tools, t("tl.src_release"), t("tl.src_release_d")), (FwSource::File, Icon::Paste, t("tl.src_file"), t("tl.src_file_d"))] {
                let on = self.source == src;
                if kit::option_card(ui, on, k.accent, title, desc, |ui| {
                    icons::show(ui, icon, 18.0, if on { k.accent } else { k.dim });
                })
                .clicked()
                {
                    self.source = src;
                }
            }
            if self.source == FwSource::File {
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.file).hint_text(t("tl.file_hint")).desired_width(f32::INFINITY));
                });
                ui.colored_label(theme::warn(), t("tl.file_warn"));
            }
            ui.add_space(6.0);
            kit::section(ui, t("tl.port"));
            ui.horizontal(|ui| {
                let sel = self.port.clone().unwrap_or_else(|| t("tl.port_auto").into());
                egui::ComboBox::from_id_salt("fw-port").selected_text(sel).truncate().width((ui.available_width() - 56.0).max(120.0)).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.port, None, t("tl.port_auto"));
                    for p in &self.ports {
                        ui.selectable_value(&mut self.port, Some(p.name.clone()), p.label());
                    }
                });
                if kit::Btn::new("").icon(Icon::Refresh).small().show(ui).on_hover_text(t("tl.rescan_tip")).clicked() {
                    self.ports = usb::scan();
                }
            });
            ui.checkbox(&mut self.allow_downgrade, t("tl.downgrade"));
            ui.checkbox(&mut self.dry_run, t("tl.dry_run"));
        });

        // comprobaciones previas en la UI (el hilo las repite)
        let mut blocker: Option<String> = None;
        if self.source == FwSource::Release {
            match self.offer() {
                None => blocker = Some(t("tl.no_fw_pick_bin").into()),
                Some(o) => {
                    let cur = self.installed.as_ref().and_then(|i| i.version);
                    let v = release::compare(cur, o.version);
                    match v {
                        release::Verdict::Upgrade => {
                            ui.colored_label(theme::tk().ok, tf!("tl.upgrade", cur.map(|c| c.to_string()).unwrap_or_default(), o.version));
                        }
                        release::Verdict::Same => {
                            ui.label(t("tl.same"));
                        }
                        release::Verdict::Downgrade => {
                            ui.colored_label(theme::warn(), t("tl.older"));
                        }
                        release::Verdict::Unknown => {
                            ui.label(t("tl.unknown"));
                        }
                    }
                    if let Err(e) = release::may_flash(v, self.allow_downgrade) {
                        blocker = Some(e.to_string());
                    }
                }
            }
        } else if self.file.trim().is_empty() {
            blocker = Some(t("tl.pick_bin").into());
        }
        if let Some(b) = &blocker {
            ui.colored_label(theme::tk().dim, b);
        }
        ui.label(egui::RichText::new(flash::BOOT_HELP).small().color(theme::tk().dim)).on_hover_text(t("tl.boot_tip"));

        ui.add_enabled_ui(!busy && blocker.is_none(), |ui| {
            if !self.confirm_flash {
                if kit::Btn::primary(if self.dry_run { t("tl.simulate") } else { t("tl.flash") }).icon(Icon::Tools).enabled(!busy && blocker.is_none()).show(ui).clicked() {
                    if self.dry_run {
                        self.launch_flash(ctx);
                    } else {
                        self.confirm_flash = true;
                    }
                }
            } else {
                ui.horizontal(|ui| {
                    ui.colored_label(theme::warn(), t("tl.flash_warn"));
                });
                ui.horizontal(|ui| {
                    if kit::Btn::danger(t("tl.yes_flash")).show(ui).clicked() {
                        self.launch_flash(ctx);
                    }
                    if kit::Btn::new(t("tl.no")).show(ui).clicked() {
                        self.confirm_flash = false;
                    }
                });
            }
        });
    }

    fn launch_flash(&mut self, ctx: &egui::Context) {
        self.confirm_flash = false;
        let opts = FlashOptions { port: self.port.clone(), dry_run: self.dry_run, ..Default::default() };
        let src = self.source;
        let file = PathBuf::from(self.file.trim());
        let offer = self.offer().cloned();
        let cur = self.installed.as_ref().and_then(|i| i.version);
        let allow = self.allow_downgrade;
        self.start(ctx, if self.dry_run { t("tl.job_dry") } else { t("tl.job_flash") }, move |rep, cancel| {
            let e = |e: riotkvm_flash::Error| e.to_string();
            let (image, kind) = match src {
                FwSource::File => {
                    let d = std::fs::read(&file).map_err(|x| format!("{}: {x}", file.display()))?;
                    rep.log(&format!("{}: {} bytes, SHA-256 {}", file.display(), d.len(), riotkvm_flash::sha256_hex(&d)));
                    (d, ImageKind::Custom)
                }
                FwSource::Release => {
                    let o = offer.ok_or(t("tl.no_fw"))?;
                    release::may_flash(release::compare(cur, o.version), allow).map_err(e)?;
                    (release::fetch_firmware(&o, rep, cancel).map_err(e)?, ImageKind::Official(o.version))
                }
            };
            match flash::run(&image, kind, &opts, rep, cancel).map_err(e)? {
                Outcome::DryRun(plan) => {
                    for l in &plan {
                        rep.log(l);
                    }
                    Ok(t("tl.dry_ok").into())
                }
                Outcome::Done { chip, flash_mb, version_after, .. } => Ok(match version_after {
                    Some(v) => tf!("tl.flashed", chip, flash_mb.unwrap_or(0), v),
                    None => tf!("tl.flashed_nover", chip),
                }),
            }
        });
    }

    fn ui_sd(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let busy = self.job.is_some();
        ui.label(tf!("tl.sd_intro", ventoy::VERSION)).on_hover_text(t("tl.sd_intro_d"));
        ui.colored_label(theme::warn(), t("tl.sd_slow"));
        if cfg!(windows) {
            ui.colored_label(theme::tk().err, t("tl.sd_windows"));
            return;
        }
        ui.add_enabled_ui(!busy, |ui| {
            if kit::Btn::new(t("tl.refresh_disks")).icon(Icon::Refresh).small().show(ui).clicked() {
                self.refresh_disks(ctx);
            }
        });
        let list = match &self.disks {
            None => {
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(theme::tk().err, e);
                return;
            }
            Some(Ok(v)) => v.clone(),
        };
        if list.is_empty() {
            ui.label(t("tl.no_disks"));
            return;
        }
        ui.add_enabled_ui(!busy, |ui| {
            for d in &list {
                let why = disks::safety(d).err().map(|e| e.to_string());
                ui.add_enabled_ui(why.is_none(), |ui| {
                    let r = ui.radio(self.disk_sel.as_deref() == Some(d.id.as_str()), d.summary());
                    if r.clicked() {
                        self.disk_sel = Some(d.id.clone());
                        self.confirm_text.clear();
                    }
                    if let Some(w) = &why {
                        r.on_disabled_hover_text(w.as_str());
                    }
                });
                if let Some(w) = why {
                    ui.label(egui::RichText::new(format!("    {}", tf!("tl.unusable", w))).small().color(theme::tk().dim));
                }
            }
        });
        let Some(d) = self.disk_sel.as_ref().and_then(|s| list.iter().find(|d| &d.id == s)).cloned() else {
            ui.label(t("tl.pick_disk"));
            return;
        };
        ui.separator();
        ui.colored_label(theme::tk().ink, tf!("tl.contents", d.id));
        for c in d.contents() {
            ui.label(format!("  {c}"));
        }
        if !d.is_riotkvm() && !d.is_card_reader() {
            ui.colored_label(theme::warn(), t("tl.odd_disk"));
        }
        if let Err(e) = ventoy::plan(d.size) {
            ui.colored_label(theme::tk().err, e.to_string());
            return;
        }
        ui.label(egui::RichText::new(t("tl.copy_isos")).color(theme::tk().data));
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal(|ui| {
                ui.label(tf!("tl.confirm", d.id));
                ui.add(egui::TextEdit::singleline(&mut self.confirm_text).desired_width(90.0));
            });
            let ok = disks::confirmed(&d, &self.confirm_text);
            if kit::Btn::danger(tf!("tl.erase", d.id)).enabled(ok).show(ui).clicked() {
                self.launch_ventoy(ctx, d.clone());
            }
            ui.label(egui::RichText::new(t("tl.admin")).small().color(theme::tk().dim));
        });
    }

    fn launch_ventoy(&mut self, ctx: &egui::Context, d: Disk) {
        let files = ventoy::theme::sd_files();
        self.start(ctx, &tf!("tl.job_ventoy", d.id), move |rep, cancel| {
            let e = |e: riotkvm_flash::Error| e.to_string();
            // paquete primero: si la descarga falla, el disco queda intacto
            let pkg = ventoy::package::load(rep, cancel).map_err(e)?;
            cancel.check().map_err(e)?;
            let d = disks::recheck(&d).map_err(e)?;
            riotkvm_flash::stage(rep, tf!("tl.unmounting", d.id));
            disks::unmount(&d).map_err(e)?;
            riotkvm_flash::stage(rep, t("tl.asking"));
            let mut dev = riotkvm_flash::rawdev::open_device(&d.raw_path, d.size).map_err(e)?;
            let rnd = ventoy::Randomness::new().map_err(e)?;
            let p = ventoy::install(&mut dev, &pkg, &rnd, &files, rep, cancel).map_err(e)?;
            ventoy::verify(&mut dev, &pkg, &rnd, &files, rep).map_err(e)?;
            drop(dev);
            Ok(tf!("tl.ventoy_done", ventoy::VERSION, d.id, riotkvm_flash::human_size(p.part1_sectors() * 512)))
        });
    }
}

fn pct(p: &Progress) -> String {
    if p.total > 1 << 20 {
        format!("{:.1}/{:.1} MB", p.done as f64 / 1e6, p.total as f64 / 1e6)
    } else {
        format!("{} %", p.done * 100 / p.total.max(1))
    }
}
