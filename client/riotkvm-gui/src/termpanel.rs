//! Cajón «Terminal»: una shell, Claude Code, Codex o cualquier orden, ya enganchada al RiotKVM de esta ventana.
//!
//! Lo lanzado hereda en el `PATH` la carpeta de la app (los `riotkvm` y `riotkvm-mcp` del mismo build) y
//! `RIOTKVM_AGENT`, el nombre con el que pide permiso al hub. A Claude Code se le pasa además `--mcp-config` y a Codex
//! `-c mcp_servers.riotkvm...`, así que tienen el MCP sin configurar nada. La sesión sigue viva con el cajón cerrado.

use crate::i18n::t;
use crate::icons::Icon;
use crate::term::{Launch, Palette, Terminal};
use crate::{kit, tf, theme};
use eframe::egui::{self, Color32};
use std::collections::HashMap;
use std::path::PathBuf;

const FILE: &str = "terminal.txt";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
    Shell,
    Claude,
    Codex,
    Custom,
}

impl Profile {
    const ALL: [Profile; 4] = [Profile::Shell, Profile::Claude, Profile::Codex, Profile::Custom];
    fn code(self) -> &'static str {
        match self {
            Profile::Shell => "shell",
            Profile::Claude => "claude",
            Profile::Codex => "codex",
            Profile::Custom => "custom",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Profile::Shell => t("tm.shell"),
            Profile::Claude => "Claude Code",
            Profile::Codex => "Codex",
            Profile::Custom => t("tm.custom"),
        }
    }
    /// Logo: Claude Code y Codex el suyo; «Otro», la llama (un guiño); la shell, el ojo de buey.
    pub fn mark(self, ui: &mut egui::Ui, size: f32, color: Color32) {
        match self {
            Profile::Custom => {
                crate::icons::brand(ui, crate::icons::Brand::Ollama, size, color);
            }
            Profile::Claude => {
                crate::icons::brand(ui, crate::icons::Brand::Claude, size, color);
            }
            Profile::Codex => {
                crate::icons::brand(ui, crate::icons::Brand::OpenAi, size, color);
            }
            Profile::Shell => {
                crate::icons::show(ui, Icon::Terminal, size, color);
            }
        }
    }

    /// Nombre del agente ante el hub (lo que sale en el diálogo de permiso y en el historial).
    fn agent(self) -> String {
        match self {
            Profile::Shell | Profile::Custom => "terminal".into(),
            p => format!("{} · terminal", p.label()),
        }
    }
}

pub struct TermPanel {
    term: Option<Terminal>,
    running: Profile,
    profile: Profile,
    /// Orden propia con la que se abrió el terminal (para reabrirlo solo si cambia).
    ran_custom: String,
    custom: String,
    /// Dar permiso sin preguntar a lo lanzado desde aquí (solo esta sesión de la ventana). Por defecto no.
    pub trust: bool,
    pub width: f32,
    /// Tamaño de letra (zoom del terminal).
    pub font: f32,
    /// Se está arrastrando el borde: se guarda al soltar.
    resized: bool,
    err: Option<String>,
    /// ¿Tiene el foco del teclado? (entonces nada va al servidor)
    pub focused: bool,
    /// «Instalar MCP» en Claude Code y Codex.
    mcp: crate::mcpinst::McpInst,
}

impl TermPanel {
    pub fn new() -> TermPanel {
        let saved = riotkvm_core::config::load(FILE).unwrap_or_default();
        let mut l = saved.lines();
        let profile = l.next().and_then(|c| Profile::ALL.into_iter().find(|p| p.code() == c.trim())).unwrap_or(Profile::Claude);
        let custom = l.next().unwrap_or_default().to_string();
        let trust = l.next().map(|s| s.trim() == "1").unwrap_or(false);
        let width = l.next().and_then(|s| s.trim().parse().ok()).unwrap_or(560.0f32).clamp(360.0, 1400.0);
        let font = l.next().and_then(|s| s.trim().parse().ok()).unwrap_or(crate::term::FONT).clamp(crate::term::FONT_MIN, crate::term::FONT_MAX);
        TermPanel { ran_custom: String::new(), term: None, running: profile, profile, custom, trust, width, font, resized: false, err: None, focused: false, mcp: crate::mcpinst::McpInst::new(mcp_path()) }
    }

    fn save(&self) {
        riotkvm_core::config::save(FILE, &format!("{}\n{}\n{}\n{:.0}\n{:.0}", self.profile.code(), self.custom.replace('\n', " "), self.trust as u8, self.width, self.font));
    }

    /// Ancho del cajón: se guarda al soltar el borde (no en cada fotograma ni con el ancho provisional del primero).
    pub fn set_width(&mut self, w: f32, dragging: bool) {
        if dragging && (w - self.width).abs() >= 1.0 {
            self.width = w;
            self.resized = true;
        } else if !dragging && std::mem::take(&mut self.resized) {
            self.save();
        }
    }

    /// ⌘+ / ⌘− / ⌘0 (Ctrl fuera de macOS) con el terminal abierto: cambian su letra, no el zoom de la ventana.
    fn zoom_keys(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        let before = self.font;
        ctx.input_mut(|i| {
            for k in [Key::Plus, Key::Equals] {
                while i.consume_key(Modifiers::COMMAND, k) || i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, k) {
                    self.font += 1.0;
                }
            }
            while i.consume_key(Modifiers::COMMAND, Key::Minus) {
                self.font -= 1.0;
            }
            if i.consume_key(Modifiers::COMMAND, Key::Num0) {
                self.font = crate::term::FONT;
            }
        });
        self.font = self.font.clamp(crate::term::FONT_MIN, crate::term::FONT_MAX);
        if self.font != before {
            self.save();
        }
    }

    /// Nombre del agente de la sesión en marcha (para darle permiso si `trust`).
    pub fn agent_name(&self) -> Option<String> {
        self.term.as_ref().filter(|t| t.exited.is_none()).map(|_| self.running.agent())
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.term = None;
        self.err = None;
        let p = self.profile;
        match launch_for(p, &self.custom).and_then(|l| Terminal::spawn(ctx, &l).map_err(|e| e.to_string())) {
            Ok(t) => {
                self.term = Some(t);
                self.running = p;
                self.ran_custom = self.custom.clone();
            }
            Err(e) => self.err = Some(e),
        }
    }

    /// Cabecera compacta del cajón (en la fila del título): qué se abre, reiniciar y sus ajustes. Devuelve `true` si
    /// se piden los ajustes del terminal.
    pub fn header(&mut self, ui: &mut egui::Ui) -> bool {
        let ctx = ui.ctx().clone();
        let mut open_settings = false;
        let r = kit::Btn::ghost("", false).icon(Icon::Settings).small().show(ui);
        if kit::tip(r, t("tm.settings"), t("tm.settings_d"), &[], "").clicked() {
            open_settings = true;
        }
        let alive = self.term.as_ref().is_some_and(|t| t.exited.is_none());
        let label = if alive { t("tm.restart").to_string() } else { tf!("tm.open", self.profile.label()) };
        let r = kit::Btn::new(label).small().show(ui);
        if kit::tip(r, t("tm.restart"), if alive { t("tm.restart_d") } else { "" }, &[], "").clicked() {
            self.start(&ctx);
        }
        let mut pick = self.profile;
        let ink = theme::tk().ink;
        egui::ComboBox::from_id_salt("term-profile").selected_text(self.profile.label()).width(120.0).show_ui(ui, |ui| {
            for p in Profile::ALL {
                ui.horizontal(|ui| {
                    p.mark(ui, 14.0, ink);
                    ui.selectable_value(&mut pick, p, p.label());
                });
            }
        });
        // el logo de lo que se abre, junto al selector (right_to_left: queda a su izquierda)
        self.profile.mark(ui, 16.0, ink);
        // elegir otro perfil lo abre al momento: los agentes retoman su sesión con su propio resume
        if pick != self.profile {
            self.profile = pick;
            self.save();
            self.start(&ctx);
        }
        open_settings
    }

    /// Ajustes › Terminal: perfil, orden propia y tamaño de letra (lo de los agentes está en Ajustes › Agentes).
    pub fn settings_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        kit::section(ui, t("tm.profile"));
        for (i, p) in Profile::ALL.into_iter().enumerate() {
            let d = ["tm.shell_d", "tm.claude_d", "tm.codex_d", "tm.custom_d"][i];
            let on = self.profile == p;
            // logos en tinta (blanco y negro); la tarjeta elegida ya se marca con su borde
            if kit::option_card(ui, on, theme::tk().accent, p.label(), t(d), |ui| {
                p.mark(ui, 18.0, if on { theme::tk().ink } else { theme::tk().dim });
            })
            .clicked()
                && !on
            {
                self.profile = p;
                self.save();
                if self.term.is_some() && (p != Profile::Custom || !self.custom.trim().is_empty()) {
                    self.start(&ctx);
                }
            }
        }
        if self.profile == Profile::Custom {
            let r = ui.add(egui::TextEdit::singleline(&mut self.custom).hint_text(t("tm.custom_hint")).font(theme::mono(12.5)).desired_width(f32::INFINITY));
            if r.lost_focus() {
                self.save();
                // con otra orden propia, se abre la nueva al salir del campo
                if self.term.is_some() && !self.custom.trim().is_empty() && (self.running != Profile::Custom || self.ran_custom != self.custom) {
                    self.start(&ctx);
                }
            }
        }
        ui.add_space(8.0);
        kit::section(ui, t("tm.font"));
        let before = self.font;
        ui.add(egui::Slider::new(&mut self.font, crate::term::FONT_MIN..=crate::term::FONT_MAX).step_by(1.0).suffix(" pt"));
        ui.label(egui::RichText::new(t("tm.font_d")).size(12.0).color(theme::tk().dim));
        if self.font != before {
            self.save();
        }
    }

    /// «Confiar en este terminal» (Ajustes › Agentes).
    pub fn trust_ui(&mut self, ui: &mut egui::Ui) {
        if ui.checkbox(&mut self.trust, t("tm.trust")).changed() {
            self.save();
        }
        ui.label(egui::RichText::new(t("tm.trust_d")).size(12.0).color(theme::tk().dim));
    }

    /// El terminal en todo el cajón, con una línea al pie. Devuelve `true` si se ha pulsado estando capturado (la
    /// ventana suelta la captura para escribir aquí).
    pub fn body(&mut self, ui: &mut egui::Ui, keys_ok: bool, sharing: bool) -> bool {
        let mut want = false;
        let k = theme::tk();
        let ctx = ui.ctx().clone();
        if self.term.is_none() && self.err.is_none() {
            self.start(&ctx);
        }
        self.zoom_keys(&ctx);
        if !sharing {
            ui.label(egui::RichText::new(t("tm.no_share")).size(12.0).color(k.err));
        }
        if let Some(e) = &self.err {
            ui.label(egui::RichText::new(tf!("tm.err", e)).size(12.0).color(k.err));
        }
        // alto real del pie (texto + separación): con 18 px quedaba cortado por la barra inferior
        let foot_h = ui.text_style_height(&egui::TextStyle::Body).max(16.0) + ui.spacing().item_spacing.y * 2.0 + 4.0;
        let pal = palette();
        let ring = k.accent;
        self.focused = false;
        if let Some(term) = self.term.as_mut() {
            let h = (ui.available_height() - foot_h - 6.0).max(80.0);
            ui.allocate_ui(egui::vec2(ui.available_width(), h), |ui| {
                let r = term.ui(ui, &pal, ring, keys_ok, self.font);
                self.focused = r.has_focus();
                want = !keys_ok && (r.clicked() || r.drag_started());
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let (txt, col) = if let Some(code) = &term.exited {
                    (tf!("tm.exited", code), k.dim)
                } else if self.focused && keys_ok {
                    (t("tm.kbd_here").to_string(), k.accent)
                } else {
                    (t("tm.kbd_click").to_string(), k.dim)
                };
                let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                kit::dot(ui.painter(), dot.center(), col, self.focused && keys_ok);
                ui.add(egui::Label::new(egui::RichText::new(txt).size(11.5).color(col)).truncate());
            });
        }
        want
    }
}

impl TermPanel {
    /// Una fila por cliente: si tiene el MCP `riotkvm` y si apunta a esta versión; botón para instalarlo o ponerlo al día.
    pub fn mcp_rows(&mut self, ui: &mut egui::Ui) {
        use crate::mcpinst::{Client, State};
        let k = theme::tk();
        let ctx = ui.ctx().clone();
        self.mcp.tick(&ctx);
        let mut act: Option<(usize, bool)> = None;
        ui.horizontal(|ui| {
            kit::section(ui, t("mcp.title"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let r = kit::Btn::ghost(t("mcp.check"), false).small().show(ui);
                if kit::tip(r, t("mcp.check"), &tf!("mcp.tip", self.mcp.target), &[], "").clicked() {
                    act = Some((usize::MAX, false));
                }
            });
        });
        for (i, c) in Client::ALL.into_iter().enumerate() {
            let st = self.mcp.states[i].clone();
            ui.horizontal(|ui| {
                let (txt, col, btn): (String, Color32, Option<&str>) = match &st {
                    State::Checking => (t("mcp.checking").into(), k.dim, None),
                    State::NoCli => (t("mcp.nocli").into(), k.dim, None),
                    State::Missing => (t("mcp.missing").into(), k.dim, Some(t("mcp.install"))),
                    State::Ok => (t("mcp.ok").into(), k.ok, None),
                    State::Other(p) => (tf!("mcp.other", p), k.dim, Some(t("mcp.update"))),
                    State::Broken(p) => (tf!("mcp.broken", p), k.err, Some(t("mcp.update"))),
                    State::Failed(e) => (tf!("mcp.failed", e), k.err, Some(t("mcp.install"))),
                };
                let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                kit::dot(ui.painter(), dot.center(), col, st == State::Ok);
                ui.label(egui::RichText::new(c.label()).font(theme::bold(12.5)).color(k.ink));
                if st == State::Checking {
                    ui.spinner();
                }
                if let Some(b) = btn {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let r = kit::Btn::new(b).small().show(ui);
                        if kit::tip(r, b, &tf!("mcp.install_d", c.label(), self.mcp.target), &[], "").clicked() {
                            act = Some((i, true));
                        }
                        ui.add(egui::Label::new(egui::RichText::new(&txt).size(12.0).color(col)).truncate());
                    });
                } else {
                    ui.add(egui::Label::new(egui::RichText::new(&txt).size(12.0).color(col)).truncate());
                }
            });
        }
        match act {
            Some((usize::MAX, _)) => self.mcp.check_all(&ctx),
            Some((i, true)) => self.mcp.install(&ctx, i),
            _ => {}
        }
        ui.add_space(4.0);
    }
}

/// Colores del terminal: oscuro en los tres temas (los agentes y sus colores ANSI se leen mejor así); el hacker en verde.
pub fn palette() -> Palette {
    let k = theme::tk();
    let c = Color32::from_rgb;
    if k.hacker {
        let g = k.accent;
        Palette {
            ansi: [c(0, 0, 0), c(255, 85, 85), g, c(230, 219, 116), c(102, 217, 239), c(190, 132, 255), c(80, 250, 200), c(190, 230, 190), c(70, 90, 70), c(255, 120, 120), g, c(240, 230, 140), c(130, 230, 250), c(210, 160, 255), c(120, 255, 220), c(230, 255, 230)],
            bg: c(0, 0, 0),
            fg: g,
            cursor: g,
            sel: c(20, 70, 30),
        }
    } else if theme::current() == theme::Theme::Claro {
        Palette {
            // tema claro: fondo blanco como los paneles, tinta y acentos de la GUI; ANSI oscurecidos para leerse sobre blanco
            ansi: [c(28, 33, 43), c(200, 40, 52), c(22, 135, 80), c(150, 105, 0), k.accent, c(125, 70, 210), c(0, 128, 150), c(110, 118, 132), c(88, 98, 118), c(225, 60, 72), c(30, 160, 100), c(180, 130, 0), c(60, 120, 230), c(150, 100, 235), c(0, 150, 175), c(28, 33, 43)],
            bg: k.surface,
            fg: k.ink,
            cursor: k.accent,
            sel: k.ghost_on,
        }
    } else {
        Palette {
            // la misma familia que el tema oscuro: pizarra azulada, acentos limpios, sin marrones ni naranjas
            ansi: [c(28, 33, 43), c(242, 92, 100), c(62, 207, 142), c(240, 200, 90), c(80, 150, 255), c(178, 128, 255), c(64, 200, 220), c(200, 208, 222), c(88, 98, 118), c(255, 122, 130), c(98, 230, 168), c(250, 218, 120), c(120, 176, 255), c(200, 160, 255), c(110, 222, 238), c(242, 245, 250)],
            bg: c(16, 19, 26),
            fg: c(222, 228, 238),
            cursor: c(80, 150, 255),
            sel: c(40, 64, 110),
        }
    }
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.canonicalize().ok()?.parent().map(PathBuf::from)
}

/// `riotkvm-mcp` del mismo build si está junto a la app; si no, el del `PATH`.
fn mcp_path() -> String {
    let name = if cfg!(windows) { "riotkvm-mcp.exe" } else { "riotkvm-mcp" };
    exe_dir().map(|d| d.join(name)).filter(|p| p.exists()).map(|p| p.display().to_string()).unwrap_or_else(|| name.into())
}

/// Comillas simples de shell POSIX.
fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Orden dentro de la shell de la persona, como login e interactiva: así encuentra `claude`, `codex`... igual que en su terminal.
fn in_shell(cmd: String) -> Option<(String, Vec<String>)> {
    if cfg!(windows) {
        Some(("cmd.exe".into(), vec!["/C".into(), cmd]))
    } else {
        let sh = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
        Some((sh, vec!["-l".into(), "-i".into(), "-c".into(), cmd]))
    }
}

pub fn launch_for(p: Profile, custom: &str) -> Result<Launch, String> {
    let agent = p.agent();
    let mut env = HashMap::new();
    env.insert("RIOTKVM_AGENT".to_string(), agent.clone());
    env.insert("RIOTKVM_TERMINAL".to_string(), "1".to_string());
    if let Some(d) = exe_dir() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let path = std::env::var("PATH").unwrap_or_default();
        env.insert("PATH".to_string(), format!("{}{sep}{path}", d.display()));
    }
    let mcp = mcp_path();
    let program = match p {
        Profile::Shell => None,
        Profile::Claude => {
            let cfg = serde_json::json!({ "mcpServers": { "riotkvm": { "command": mcp, "args": [], "env": { "RIOTKVM_AGENT": agent } } } });
            let dir = riotkvm_core::config::state_dir().ok_or("sin directorio de estado")?;
            let _ = std::fs::create_dir_all(&dir);
            let f = dir.join("terminal-mcp.json");
            std::fs::write(&f, cfg.to_string()).map_err(|e| e.to_string())?;
            in_shell(format!("claude --mcp-config {}", sq(&f.display().to_string())))
        }
        Profile::Codex => {
            let toml_str = |s: &str| serde_json::Value::String(s.into()).to_string(); // misma sintaxis de cadena que TOML básico
            in_shell(format!(
                "codex -c {} -c {}",
                sq(&format!("mcp_servers.riotkvm.command={}", toml_str(&mcp))),
                sq(&format!("mcp_servers.riotkvm.env.RIOTKVM_AGENT={}", toml_str(&agent)))
            ))
        }
        Profile::Custom => {
            let c = custom.trim();
            if c.is_empty() {
                return Err(t("tm.custom_empty").into());
            }
            in_shell(c.to_string())
        }
    };
    let cwd = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    Ok(Launch { program, cwd, env })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cada_perfil_lleva_nombre_y_path_de_la_app() {
        let l = launch_for(Profile::Shell, "").unwrap();
        assert!(l.program.is_none());
        assert_eq!(l.env["RIOTKVM_AGENT"], "terminal");
        let d = exe_dir().unwrap().display().to_string();
        assert!(l.env["PATH"].starts_with(&d));
        let l = launch_for(Profile::Codex, "").unwrap();
        let (_, args) = l.program.unwrap();
        let cmd = args.last().unwrap();
        assert!(cmd.starts_with("codex -c 'mcp_servers.riotkvm.command=\""), "{cmd}");
        assert!(cmd.contains("RIOTKVM_AGENT=\"Codex · terminal\""), "{cmd}");
        assert!(launch_for(Profile::Custom, "  ").is_err());
        let (_, args) = launch_for(Profile::Custom, "htop").unwrap().program.unwrap();
        assert_eq!(args.last().unwrap(), "htop");
    }

    #[test]
    fn comillas_de_shell() {
        assert_eq!(sq("a b"), "'a b'");
        assert_eq!(sq("it's"), "'it'\\''s'");
    }
}
