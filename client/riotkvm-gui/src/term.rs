//! Terminal integrado: una shell real (o `claude`, `codex`...) en una PTY, pintada con egui.
//!
//! La PTY y el emulador son de `alacritty_terminal` (macOS/Linux con PTY, Windows con ConPTY); aquí solo se traduce el
//! teclado de egui a secuencias xterm y se pinta la rejilla. Mientras el terminal tiene el foco, el teclado es suyo y no
//! llega al servidor; con el vídeo capturado, al revés.

use alacritty_terminal::event::{Event as TEvent, EventListener, Notify, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, Msg, Notifier};
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color as AColor, CursorShape, NamedColor, Rgb};
use alacritty_terminal::Term as ATerm;
use eframe::egui::{self, Color32, Key, Modifiers, Pos2, Rect, Sense, Vec2};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// Lo que se lanza en el terminal.
#[derive(Clone, Debug, Default)]
pub struct Launch {
    /// Programa y argumentos; `None` = la shell de la persona.
    pub program: Option<(String, Vec<String>)>,
    pub cwd: Option<PathBuf>,
    pub env: HashMap<String, String>,
}

#[derive(Clone)]
struct Proxy {
    tx: Sender<TEvent>,
    ctx: egui::Context,
}

impl EventListener for Proxy {
    fn send_event(&self, e: TEvent) {
        let _ = self.tx.send(e);
        self.ctx.request_repaint();
    }
}

/// Colores del terminal: 16 ANSI + fondo, texto, cursor y selección.
#[derive(Clone, Copy)]
pub struct Palette {
    pub ansi: [Color32; 16],
    pub bg: Color32,
    pub fg: Color32,
    pub cursor: Color32,
    pub sel: Color32,
}

pub struct Terminal {
    term: Arc<FairMutex<ATerm<Proxy>>>,
    notifier: Notifier,
    events: Receiver<TEvent>,
    cols: usize,
    rows: usize,
    cell: Vec2,
    /// `Some(texto)` cuando el proceso ha terminado.
    pub exited: Option<String>,
    pub title: String,
    selecting: bool,
    /// Líneas de rueda acumuladas (el desplazamiento suave llega en fracciones).
    wheel_acc: f32,
}

/// Tamaño de letra del terminal: por defecto y límites del zoom (⌘+ / ⌘− / ⌘0).
pub const FONT: f32 = 13.0;
pub const FONT_MIN: f32 = 8.0;
pub const FONT_MAX: f32 = 32.0;
/// Líneas de historial por terminal (alacritty trae 10 000). Cada línea guarda una celda de ~24 bytes por columna: con
/// 200 columnas son ~4,8 KB, así que 10 000 líneas llegaban a ~48 MB por pestaña en una sesión larga; 5 000 (~24 MB)
/// sigue cubriendo con holgura un arranque, un `dmesg` o un log de instalación.
pub const SCROLLBACK: usize = 5_000;

impl Terminal {
    pub fn spawn(ctx: &egui::Context, launch: &Launch) -> std::io::Result<Terminal> {
        let (cols, rows) = (80usize, 24usize);
        let (tx, events) = channel();
        let proxy = Proxy { tx, ctx: ctx.clone() };
        let mut env = launch.env.clone();
        env.entry("TERM".into()).or_insert_with(|| "xterm-256color".into());
        env.entry("COLORTERM".into()).or_insert_with(|| "truecolor".into());
        // fondo claro u oscuro para quien lo mire (vim, less, algunos CLI): "texto;fondo" en índices ANSI
        env.entry("COLORFGBG".into()).or_insert_with(|| if crate::theme::current() == crate::theme::Theme::Claro { "0;15" } else { "15;0" }.into());
        let opts = tty::Options {
            shell: launch.program.clone().map(|(p, a)| tty::Shell::new(p, a)),
            working_directory: launch.cwd.clone(),
            drain_on_exit: true,
            env,
            ..Default::default()
        };
        let ws = WindowSize { num_lines: rows as u16, num_cols: cols as u16, cell_width: 8, cell_height: 16 };
        let pty = tty::new(&opts, ws, 0)?;
        let term = Arc::new(FairMutex::new(ATerm::new(Config { scrolling_history: SCROLLBACK, ..Config::default() }, &TermSize::new(cols, rows), proxy.clone())));
        let el = EventLoop::new(term.clone(), proxy, pty, true, false)?;
        let notifier = Notifier(el.channel());
        el.spawn();
        Ok(Terminal { term, notifier, events, cols, rows, cell: Vec2::new(8.0, 16.0), exited: None, title: String::new(), selecting: false, wheel_acc: 0.0 })
    }

    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        let b: Vec<u8> = bytes.into();
        if !b.is_empty() && self.exited.is_none() {
            self.notifier.notify(b);
        }
    }

    /// Texto pegado: con «bracketed paste» si el programa lo pidió (así un pegado de varias líneas no se ejecuta solo).
    pub fn paste(&self, text: &str) {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        if bracketed {
            let clean = text.replace('\x1b', "");
            self.write(format!("\x1b[200~{clean}\x1b[201~"));
        } else {
            self.write(text.replace("\r\n", "\r").replace('\n', "\r"));
        }
    }

    fn pump(&mut self, ctx: &egui::Context, pal: &Palette) {
        while let Ok(e) = self.events.try_recv() {
            match e {
                TEvent::PtyWrite(s) => self.write(s),
                TEvent::Title(t) => self.title = t,
                TEvent::ResetTitle => self.title.clear(),
                TEvent::ClipboardStore(_, s) => ctx.copy_text(s),
                TEvent::TextAreaSizeRequest(f) => {
                    let s = f(self.window_size());
                    self.write(s);
                }
                TEvent::ColorRequest(i, f) => {
                    let c = match i {
                        0..=15 => pal.ansi[i],
                        257 => pal.bg,
                        258 => pal.cursor,
                        _ => pal.fg,
                    };
                    self.write(f(Rgb { r: c.r(), g: c.g(), b: c.b() }));
                }
                TEvent::ChildExit(st) => self.exited = Some(st.code().map(|c| crate::tf!("tm.exit_code", c)).unwrap_or_else(|| crate::i18n::t("tm.exit_done").into())),
                TEvent::Exit => {
                    if self.exited.is_none() {
                        self.exited = Some(crate::i18n::t("tm.exit_done").into());
                    }
                }
                _ => {}
            }
        }
    }

    fn window_size(&self) -> WindowSize {
        WindowSize { num_lines: self.rows as u16, num_cols: self.cols as u16, cell_width: self.cell.x as u16, cell_height: self.cell.y as u16 }
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        if (cols, rows) == (self.cols, self.rows) || cols < 2 || rows < 1 {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        self.term.lock().resize(TermSize::new(cols, rows));
        let _ = self.notifier.0.send(Msg::Resize(self.window_size()));
    }

    fn point_at(&self, rect: Rect, pos: Pos2, offset: usize) -> (Point, Side) {
        let x = ((pos.x - rect.min.x) / self.cell.x).max(0.0);
        let col = (x as usize).min(self.cols.saturating_sub(1));
        let row = (((pos.y - rect.min.y) / self.cell.y).max(0.0) as usize).min(self.rows.saturating_sub(1));
        let side = if x.fract() < 0.5 { Side::Left } else { Side::Right };
        (Point::new(Line(row as i32 - offset as i32), Column(col)), side)
    }

    /// Pinta el terminal en todo el sitio disponible y, si tiene el foco (y no hay captura: `keys_ok`), le pasa el teclado. Devuelve la respuesta del área.
    pub fn ui(&mut self, ui: &mut egui::Ui, pal: &Palette, focus_ring: Color32, keys_ok: bool, font_size: f32) -> egui::Response {
        let ctx = ui.ctx().clone();
        self.pump(&ctx, pal);
        let font = egui::FontId::monospace(font_size);
        let bold = egui::FontId::new(font_size, egui::FontFamily::Name("mono-b".into()));
        let (cw, ch) = ctx.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        self.cell = Vec2::new(cw.max(1.0), ch.ceil().max(1.0));
        let avail = ui.available_size();
        let (rect, resp) = ui.allocate_exact_size(avail, Sense::click_and_drag());
        let pad = 6.0;
        let inner = rect.shrink(pad);
        let cols = (inner.width() / self.cell.x).floor().max(2.0) as usize;
        let rows = (inner.height() / self.cell.y).floor().max(1.0) as usize;
        self.resize(cols, rows);

        if resp.clicked() || resp.drag_started() {
            resp.request_focus();
        }
        // ficheros arrastrados al terminal: sus rutas, entre comillas simples (como Terminal.app). Claude Code y otros
        // agentes adjuntan así imágenes y documentos
        let dropped: Vec<std::path::PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !dropped.is_empty() {
            let line = dropped.iter().map(|p| shell_quote(&p.display().to_string())).collect::<Vec<_>>().join(" ");
            self.paste(&format!("{line} "));
            resp.request_focus();
        }
        let focused = resp.has_focus() && keys_ok;
        if focused {
            // que egui no se quede Tab, flechas ni Esc para mover el foco entre widgets
            ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true }));
            self.keyboard(ui);
        }

        // rueda: si el programa pidió el ratón (Claude Code, htop, vim con mouse=a) se le envía como rueda; si no, en
        // pantallas alternativas con «alternate scroll» (less) flechas; en la normal, historial
        let offset = self.term.lock().grid().display_offset();
        if resp.hovered() {
            self.wheel_acc += ui.input(|i| i.smooth_scroll_delta.y) / self.cell.y;
            let lines = self.wheel_acc.trunc() as i32;
            if lines != 0 {
                self.wheel_acc -= lines as f32;
                let mut t = self.term.lock();
                let m = *t.mode();
                if m.intersects(TermMode::MOUSE_MODE) {
                    drop(t);
                    let at = ui.input(|i| i.pointer.hover_pos()).unwrap_or(inner.min) - inner.min;
                    let col = ((at.x / self.cell.x).max(0.0) as usize).min(self.cols.saturating_sub(1)) + 1;
                    let row = ((at.y / self.cell.y).max(0.0) as usize).min(self.rows.saturating_sub(1)) + 1;
                    let btn = if lines > 0 { 64u8 } else { 65 };
                    let one: Vec<u8> = if m.contains(TermMode::SGR_MOUSE) {
                        format!("\x1b[<{btn};{col};{row}M").into_bytes()
                    } else {
                        vec![0x1b, b'[', b'M', 32 + btn, (32 + col.min(223)) as u8, (32 + row.min(223)) as u8]
                    };
                    self.write(one.repeat(lines.unsigned_abs() as usize));
                } else if m.contains(TermMode::ALT_SCREEN) && m.contains(TermMode::ALTERNATE_SCROLL) {
                    drop(t);
                    let seq = if lines > 0 { "\x1bOA" } else { "\x1bOB" };
                    self.write(seq.repeat(lines.unsigned_abs() as usize));
                } else {
                    t.scroll_display(Scroll::Delta(lines));
                }
            }
        } else {
            self.wheel_acc = 0.0;
        }
        if let Some(pos) = resp.interact_pointer_pos() {
            let (p, side) = self.point_at(inner, pos, offset);
            if resp.drag_started() {
                self.term.lock().selection = Some(Selection::new(SelectionType::Simple, p, side));
                self.selecting = true;
            } else if resp.dragged() && self.selecting {
                if let Some(s) = self.term.lock().selection.as_mut() {
                    s.update(p, side);
                }
            }
        }
        if resp.drag_stopped() {
            self.selecting = false;
        }
        if resp.clicked() {
            self.term.lock().selection = None;
        }
        if resp.double_clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let (p, side) = self.point_at(inner, pos, offset);
                self.term.lock().selection = Some(Selection::new(SelectionType::Semantic, p, side));
            }
        }

        self.paint(ui, rect, inner, pal, &font, &bold, focused, focus_ring);
        resp
    }

    #[allow(clippy::too_many_arguments)]
    fn paint(&self, ui: &egui::Ui, rect: Rect, inner: Rect, pal: &Palette, font: &egui::FontId, bold: &egui::FontId, focused: bool, ring: Color32) {
        // contraste mínimo solo con fondo claro (en oscuro los colores de los programas ya están pensados para él)
        let light = pal.bg.r() as u32 + pal.bg.g() as u32 + pal.bg.b() as u32 > 384;
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 6.0, pal.bg);
        let t = self.term.lock();
        let content = t.renderable_content();
        let offset = content.display_offset as i32;
        let sel = content.selection;
        let mode = content.mode;
        let colors = content.colors;
        let resolve = |c: AColor, fg: bool, flags: Flags| -> Color32 {
            match c {
                AColor::Spec(Rgb { r, g, b }) => Color32::from_rgb(r, g, b),
                AColor::Indexed(i) => {
                    let i = i as usize;
                    if let Some(Rgb { r, g, b }) = colors[i] {
                        return Color32::from_rgb(r, g, b);
                    }
                    let i = if fg && flags.contains(Flags::BOLD) && i < 8 { i + 8 } else { i };
                    indexed(i, pal)
                }
                AColor::Named(n) => {
                    if let Some(Rgb { r, g, b }) = colors[n] {
                        return Color32::from_rgb(r, g, b);
                    }
                    named(n, pal, fg && flags.contains(Flags::BOLD))
                }
            }
        };
        // filas: tramos del mismo estilo, cada uno en su columna (la rejilla manda aunque una letra venga de otra fuente)
        let mut runs: Vec<(usize, usize, String, Color32, Color32, Flags)> = Vec::new();
        for cell in content.display_iter {
            let row = (cell.point.line.0 + offset) as usize;
            let col = cell.point.column.0;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let mut fg = resolve(cell.fg, true, cell.flags);
            let mut bg = resolve(cell.bg, false, cell.flags);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg = fg.lerp_to_gamma(bg, 0.35); // atenuado hacia el fondo real, sin transparencia
            }
            if sel.map(|s| s.contains(cell.point)).unwrap_or(false) {
                bg = pal.sel;
            }
            let fg = if light { min_contrast(fg, bg) } else { fg };
            let c = if cell.flags.contains(Flags::HIDDEN) { ' ' } else { cell.c };
            let style = cell.flags & (Flags::BOLD | Flags::ITALIC | Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
            match runs.last_mut() {
                Some(r) if r.0 == row && r.1 + r.2.chars().count() == col && r.3 == fg && r.4 == bg && r.5 == style && !cell.flags.contains(Flags::WIDE_CHAR) => r.2.push(c),
                _ => runs.push((row, col, c.to_string(), fg, bg, style | (cell.flags & Flags::WIDE_CHAR))),
            }
        }
        let (cw, ch) = (self.cell.x, self.cell.y);
        for (row, col, text, fg, bg, flags) in &runs {
            let n = text.chars().count() as f32 * if flags.contains(Flags::WIDE_CHAR) { 2.0 } else { 1.0 };
            let at = inner.min + Vec2::new(*col as f32 * cw, *row as f32 * ch);
            if *bg != pal.bg {
                p.rect_filled(Rect::from_min_size(at, Vec2::new(n * cw, ch)), 0.0, *bg);
            }
            if text.trim().is_empty() {
                continue;
            }
            let f = if flags.contains(Flags::BOLD) { bold.clone() } else { font.clone() };
            p.text(at, egui::Align2::LEFT_TOP, text, f, *fg);
            if flags.intersects(Flags::ALL_UNDERLINES) {
                p.hline(at.x..=at.x + n * cw, at.y + ch - 1.5, egui::Stroke::new(1.0, *fg));
            }
            if flags.contains(Flags::STRIKEOUT) {
                p.hline(at.x..=at.x + n * cw, at.y + ch * 0.55, egui::Stroke::new(1.0, *fg));
            }
        }
        // cursor
        if mode.contains(TermMode::SHOW_CURSOR) && content.cursor.shape != CursorShape::Hidden {
            let cp = content.cursor.point;
            let row = cp.line.0 + offset;
            if row >= 0 && (row as usize) < self.rows {
                let at = inner.min + Vec2::new(cp.column.0 as f32 * cw, row as f32 * ch);
                let r = Rect::from_min_size(at, Vec2::new(cw, ch));
                if !focused {
                    p.rect_stroke(r, 0.0, egui::Stroke::new(1.0, pal.cursor), egui::StrokeKind::Inside);
                } else {
                    match content.cursor.shape {
                        CursorShape::Beam => {
                            p.rect_filled(Rect::from_min_size(at, Vec2::new(2.0, ch)), 0.0, pal.cursor);
                        }
                        CursorShape::Underline => {
                            p.rect_filled(Rect::from_min_size(at + Vec2::new(0.0, ch - 2.0), Vec2::new(cw, 2.0)), 0.0, pal.cursor);
                        }
                        _ => {
                            p.rect_filled(r, 0.0, pal.cursor);
                            let ch_under = t.grid()[cp].c;
                            if ch_under != ' ' {
                                p.text(at, egui::Align2::LEFT_TOP, ch_under, font.clone(), pal.bg);
                            }
                        }
                    }
                }
            }
        }
        drop(t);
        p.rect_stroke(rect, 6.0, egui::Stroke::new(if focused { 2.0 } else { 1.0 }, if focused { ring } else { pal.bg.lerp_to_gamma(pal.fg, 0.18) }), egui::StrokeKind::Inside);
    }

    fn keyboard(&mut self, ui: &egui::Ui) {
        let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
        let events = ui.input(|i| i.events.clone());
        // Cmd+V (Ctrl+Shift+V fuera de macOS) sin texto en el portapapeles: si hay una imagen, se guarda en un PNG y se pega
        // su ruta (Claude Code la adjunta como imagen)
        let paste_key = events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::V, pressed: true, modifiers, .. } if if cfg!(target_os = "macos") { modifiers.mac_cmd } else { modifiers.ctrl && modifiers.shift }));
        if paste_key && !events.iter().any(|e| matches!(e, egui::Event::Paste(s) if !s.is_empty())) {
            if let Some(p) = crate::clip::save_image() {
                self.paste(&format!("{} ", shell_quote(&p.display().to_string())));
                return;
            }
        }
        let mut out: Vec<u8> = Vec::new();
        for ev in events {
            match ev {
                egui::Event::Text(s) => out.extend_from_slice(s.as_bytes()),
                egui::Event::Paste(s) => {
                    if !out.is_empty() {
                        self.write(std::mem::take(&mut out));
                    }
                    self.paste(&s);
                }
                egui::Event::Copy => {
                    let sel = self.term.lock().selection_to_string().filter(|s| !s.is_empty());
                    match sel {
                        Some(s) => ui.ctx().copy_text(s),
                        // en Linux/Windows Ctrl+C llega como «Copiar»: sin selección es interrumpir
                        None if !cfg!(target_os = "macos") => out.push(0x03),
                        None => {}
                    }
                }
                egui::Event::Cut if !cfg!(target_os = "macos") => out.push(0x18),
                egui::Event::Key { key, pressed: true, modifiers, .. } => {
                    if let Some(seq) = key_bytes(key, modifiers, app_cursor) {
                        out.extend_from_slice(&seq);
                    }
                }
                _ => {}
            }
        }
        if !out.is_empty() {
            // escribir devuelve la vista al final (como cualquier terminal)
            {
                let mut t = self.term.lock();
                t.scroll_display(Scroll::Bottom);
                t.selection = None;
            }
            self.write(out);
        }
    }

    pub fn shutdown(&self) {
        let _ = self.notifier.0.send(Msg::Shutdown);
    }

    /// Texto visible (pruebas).
    #[cfg(test)]
    fn screen_text(&self) -> String {
        use alacritty_terminal::grid::Dimensions;
        let t = self.term.lock();
        let g = t.grid();
        let mut s = String::new();
        for l in 0..g.screen_lines() {
            for c in 0..g.columns() {
                s.push(g[Line(l as i32)][Column(c)].c);
            }
            s.push('\n');
        }
        s
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Modificadores al estilo xterm: 1 + shift(1) + alt(2) + ctrl(4).
fn xmods(m: Modifiers) -> u8 {
    1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8
}

/// Tecla de egui -> bytes para la PTY. El texto normal llega por `Event::Text`; aquí van las teclas especiales y Ctrl/Alt.
pub fn key_bytes(key: Key, m: Modifiers, app_cursor: bool) -> Option<Vec<u8>> {
    let csi_mod = |final_: char| -> Vec<u8> {
        let x = xmods(m);
        if x > 1 {
            format!("\x1b[1;{x}{final_}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{final_}").into_bytes()
        } else {
            format!("\x1b[{final_}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        let x = xmods(m);
        if x > 1 { format!("\x1b[{n};{x}~") } else { format!("\x1b[{n}~") }.into_bytes()
    };
    let alt = |b: &[u8]| -> Vec<u8> {
        if m.alt {
            let mut v = vec![0x1b];
            v.extend_from_slice(b);
            v
        } else {
            b.to_vec()
        }
    };
    Some(match key {
        // Mayús+Intro: salto de línea en Claude Code y compañía (como Opción+Intro)
        Key::Enter if m.shift || m.alt => b"\x1b\r".to_vec(),
        Key::Enter => b"\r".to_vec(),
        Key::Backspace if m.ctrl => alt(&[0x08]),
        Key::Backspace => alt(&[0x7f]),
        Key::Tab if m.shift => b"\x1b[Z".to_vec(),
        Key::Tab => b"\t".to_vec(),
        Key::Escape => b"\x1b".to_vec(),
        Key::ArrowUp => csi_mod('A'),
        Key::ArrowDown => csi_mod('B'),
        Key::ArrowRight => csi_mod('C'),
        Key::ArrowLeft => csi_mod('D'),
        Key::Home => csi_mod('H'),
        Key::End => csi_mod('F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => csi_f('P', m),
        Key::F2 => csi_f('Q', m),
        Key::F3 => csi_f('R', m),
        Key::F4 => csi_f('S', m),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        _ if m.ctrl && !m.command_only_mac() => {
            let b = ctrl_byte(key)?;
            alt(&[b])
        }
        // Alt+letra (Meta): en macOS Opción escribe símbolos (@, #...) y llega como texto, así que solo fuera de macOS
        _ if m.alt && !cfg!(target_os = "macos") => {
            let n = key.name();
            if n.len() == 1 {
                let c = if m.shift { n.to_string() } else { n.to_lowercase() };
                alt(c.as_bytes())
            } else {
                return None;
            }
        }
        _ => return None,
    })
}

fn csi_f(c: char, m: Modifiers) -> Vec<u8> {
    let x = xmods(m);
    if x > 1 { format!("\x1b[1;{x}{c}") } else { format!("\x1bO{c}") }.into_bytes()
}

fn ctrl_byte(key: Key) -> Option<u8> {
    let n = key.name();
    if n.len() == 1 {
        let c = n.as_bytes()[0].to_ascii_uppercase();
        if c.is_ascii_uppercase() {
            return Some(c & 0x1f);
        }
    }
    Some(match key {
        Key::Space => 0x00,
        Key::OpenBracket => 0x1b,
        Key::Backslash => 0x1c,
        Key::CloseBracket => 0x1d,
        Key::Minus => 0x1f,
        _ => return None,
    })
}

trait MacCmd {
    fn command_only_mac(&self) -> bool;
}
impl MacCmd for Modifiers {
    /// En macOS Cmd+letra es de la app (copiar, pegar...), no del terminal.
    fn command_only_mac(&self) -> bool {
        cfg!(target_os = "macos") && self.mac_cmd
    }
}

fn named(n: NamedColor, pal: &Palette, bright: bool) -> Color32 {
    let i = n as usize;
    match n {
        NamedColor::Foreground | NamedColor::BrightForeground => pal.fg,
        NamedColor::DimForeground => pal.fg.gamma_multiply(0.66),
        NamedColor::Background => pal.bg,
        NamedColor::Cursor => pal.cursor,
        _ if i < 8 && bright => pal.ansi[i + 8],
        _ if i < 16 => pal.ansi[i],
        // Dim*: 259.. = negro atenuado...
        _ if (259..267).contains(&i) => pal.ansi[i - 259].gamma_multiply(0.66),
        _ => pal.fg,
    }
}

fn indexed(i: usize, pal: &Palette) -> Color32 {
    match i {
        0..=15 => pal.ansi[i],
        16..=231 => {
            let v = |x: usize| if x == 0 { 0 } else { (x * 40 + 55) as u8 };
            let n = i - 16;
            Color32::from_rgb(v(n / 36), v((n / 6) % 6), v(n % 6))
        }
        232..=255 => {
            let g = (8 + (i - 232) * 10) as u8;
            Color32::from_rgb(g, g, g)
        }
        _ => pal.fg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn teclas_especiales() {
        let n = Modifiers::NONE;
        assert_eq!(key_bytes(Key::Enter, n, false).unwrap(), b"\r");
        assert_eq!(key_bytes(Key::Enter, Modifiers::SHIFT, false).unwrap(), b"\x1b\r");
        assert_eq!(key_bytes(Key::ArrowUp, n, false).unwrap(), b"\x1b[A");
        assert_eq!(key_bytes(Key::ArrowUp, n, true).unwrap(), b"\x1bOA");
        assert_eq!(key_bytes(Key::ArrowLeft, Modifiers::CTRL, false).unwrap(), b"\x1b[1;5D");
        assert_eq!(key_bytes(Key::Tab, Modifiers::SHIFT, false).unwrap(), b"\x1b[Z");
        assert_eq!(key_bytes(Key::Delete, n, false).unwrap(), b"\x1b[3~");
        assert_eq!(key_bytes(Key::F5, n, false).unwrap(), b"\x1b[15~");
        assert_eq!(key_bytes(Key::C, Modifiers::CTRL, false).unwrap(), [0x03]);
        assert_eq!(key_bytes(Key::D, Modifiers::CTRL, false).unwrap(), [0x04]);
        assert_eq!(key_bytes(Key::Backspace, n, false).unwrap(), [0x7f]);
        assert!(key_bytes(Key::A, n, false).is_none(), "las letras llegan como texto");
    }

    #[cfg(unix)]
    #[test]
    fn la_shell_corre_y_se_ve_en_la_rejilla() {
        let ctx = egui::Context::default();
        let launch = Launch { program: Some(("/bin/sh".into(), vec!["-c".into(), "printf 'hola terminal'; sleep 2".into()])), ..Default::default() };
        let mut t = Terminal::spawn(&ctx, &launch).expect("pty");
        let pal = Palette { ansi: [Color32::WHITE; 16], bg: Color32::BLACK, fg: Color32::WHITE, cursor: Color32::WHITE, sel: Color32::GRAY };
        let mut ok = false;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(40));
            t.pump(&ctx, &pal);
            if t.screen_text().contains("hola terminal") {
                ok = true;
                break;
            }
        }
        assert!(ok, "{}", t.screen_text());
    }

    #[cfg(unix)]
    #[test]
    fn lo_que_se_escribe_llega_al_programa() {
        let ctx = egui::Context::default();
        let launch = Launch { program: Some(("/bin/sh".into(), vec!["-c".into(), "read x; echo \"leido:$x\"; sleep 2".into()])), ..Default::default() };
        let mut t = Terminal::spawn(&ctx, &launch).expect("pty");
        let pal = Palette { ansi: [Color32::WHITE; 16], bg: Color32::BLACK, fg: Color32::WHITE, cursor: Color32::WHITE, sel: Color32::GRAY };
        std::thread::sleep(std::time::Duration::from_millis(200));
        t.write("abc\r");
        let mut ok = false;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(40));
            t.pump(&ctx, &pal);
            if t.screen_text().contains("leido:abc") {
                ok = true;
                break;
            }
        }
        assert!(ok, "{}", t.screen_text());
    }

    #[test]
    fn el_proceso_que_termina_se_marca() {
        let ctx = egui::Context::default();
        #[cfg(unix)]
        let launch = Launch { program: Some(("/bin/sh".into(), vec!["-c".into(), "exit 3".into()])), ..Default::default() };
        #[cfg(windows)]
        let launch = Launch { program: Some(("cmd.exe".into(), vec!["/C".into(), "exit 3".into()])), ..Default::default() };
        let mut t = Terminal::spawn(&ctx, &launch).expect("pty");
        let pal = Palette { ansi: [Color32::WHITE; 16], bg: Color32::BLACK, fg: Color32::WHITE, cursor: Color32::WHITE, sel: Color32::GRAY };
        for _ in 0..75 {
            std::thread::sleep(std::time::Duration::from_millis(40));
            t.pump(&ctx, &pal);
            if t.exited.is_some() {
                break;
            }
        }
        assert!(t.exited.is_some());
    }

    #[test]
    fn paleta_256() {
        let pal = Palette { ansi: [Color32::RED; 16], bg: Color32::BLACK, fg: Color32::WHITE, cursor: Color32::WHITE, sel: Color32::GRAY };
        assert_eq!(indexed(16, &pal), Color32::from_rgb(0, 0, 0));
        assert_eq!(indexed(231, &pal), Color32::from_rgb(255, 255, 255));
        assert_eq!(indexed(232, &pal), Color32::from_rgb(8, 8, 8));
        assert_eq!(indexed(3, &pal), Color32::RED);
    }
}

/// Ruta para la shell: entre comillas simples si hace falta (espacios, acentos, paréntesis...).
fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+@:%,".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Contraste mínimo (como el de iTerm): los programas pintan con colores fijos pensados para fondo oscuro (los grises de
/// Claude Code, por ejemplo) y en el tema claro no se leían. Si el texto no llega a 7:1 (WCAG AAA) contra su fondo, se
/// oscurece o aclara, manteniendo el tono, hasta llegar.
fn min_contrast(fg: Color32, bg: Color32) -> Color32 {
    fn lum(c: Color32) -> f32 {
        let ch = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
    }
    let ratio = |a: f32, b: f32| (a.max(b) + 0.05) / (a.min(b) + 0.05);
    const MIN: f32 = 7.0;
    let lb = lum(bg);
    if ratio(lum(fg), lb) >= MIN {
        return fg;
    }
    let target = if lb > 0.18 { Color32::BLACK } else { Color32::WHITE };
    let mut c = fg;
    for i in 1..=20 {
        c = fg.lerp_to_gamma(target, i as f32 / 20.0);
        if ratio(lum(c), lb) >= MIN {
            break;
        }
    }
    c
}
