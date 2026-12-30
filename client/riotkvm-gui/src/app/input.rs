//! Entrada de la ventana hacia el servidor: teclas, botones, rueda y movimiento (absoluto o relativo), con la
//! vía de respaldo por eventos de ventana cuando el hook no está.

use super::*;

impl App {
    fn flush_mouse(&self, abs: &mut Option<(i64, i64)>, rel: &mut (i64, i64)) {
        if let Some((x, y)) = abs.take() {
            dlog::bump(&MOVES);
            self.send(Cmd::MouseAbs { x, y });
        }
        if *rel != (0, 0) {
            dlog::bump(&MOVES);
            self.send(Cmd::MouseRel { dx: rel.0, dy: rel.1 });
            *rel = (0, 0);
        }
    }

    /// Posición en pantalla -> coordenadas absolutas 0..32767 según la resolución mostrada.
    fn abs_at(&self, pos: Pos2, img: Rect) -> (i64, i64) {
        map_abs(pos, img, self.vsize, self.area)
    }

    pub(super) fn handle_input(&mut self, ctx: &egui::Context, img: Rect, hovered_video: bool, clicked_video: bool) {
        if dlog::enabled() {
            for e in ctx.input(|i| i.events.clone()) {
                if let egui::Event::PointerButton { pos, button, pressed, .. } = e {
                    dlog!("ventana: botón {button:?} {} en {pos:?} (captura={}, vídeo={img:?})", if pressed { "down" } else { "up" }, self.captured);
                }
            }
        }
        if self.hook_ok && hook::take_paste() {
            self.paste_clipboard();
        }
        if hook::take_cancel() && self.job.is_some() {
            self.cancel_job();
        }
        if self.hook_ok && hook::take_chord_release() {
            self.set_capture_why(ctx, false, "atajo Ctrl+Shift+F12 (hook)");
        }
        let focused = ctx.input(|i| i.focused);
        if self.captured && !focused && !self.opts.start_captured {
            self.set_capture_why(ctx, false, "pérdida de foco"); // suelta todo (kall, mbr 0, mba 0)
        }
        if !self.captured {
            if clicked_video {
                self.set_capture(ctx, true);
            }
            // sin captura: Esc cancela un trabajo; atajo de pegar; Ctrl+V (texto del portapapeles de la ventana)
            let evs = ctx.input(|i| i.events.clone());
            if self.job.is_some() && evs.iter().any(|e| matches!(e, egui::Event::Key { key: Key::Escape, pressed: true, .. })) {
                self.cancel_job();
            }
            if self.drawer == Some(Drawer::Terminal) && self.termp.focused {
                return; // el teclado y el pegado son del terminal
            }
            let chord = evs.iter().any(|e| self.paste_chord_hit(e));
            if chord {
                self.paste_clipboard();
            } else {
                for e in &evs {
                    if let egui::Event::Paste(t) = e {
                        self.start_paste(t.clone());
                    }
                }
            }
            return;
        }
        // con captura, los eventos apartados en `raw_input_hook` (egui ya no ve las teclas)
        let events = if self.cap_events.is_empty() { ctx.input(|i| i.events.clone()) } else { std::mem::take(&mut self.cap_events) };
        if self.job.is_some() {
            // pegado o repetición en curso: no se reenvía nada (Esc cancela); el hook ya traga las teclas
            if events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::Escape, pressed: true, .. })) {
                self.cancel_job();
            }
            return;
        }
        let rel = self.mode == MouseMode::Relative;
        let (mut pend_abs, mut pend_rel): (Option<(i64, i64)>, (i64, i64)) = (None, (0, 0));
        for ev in &events {
            // el orden respecto a teclas, botones y rueda se conserva: antes de ellos se vuelca el movimiento acumulado
            if matches!(ev, egui::Event::Key { .. } | egui::Event::PointerButton { .. } | egui::Event::MouseWheel { .. }) {
                self.flush_mouse(&mut pend_abs, &mut pend_rel);
            }
            match ev {
                egui::Event::Key { key, physical_key, pressed, repeat, modifiers, .. } => {
                    if self.paste_chord_hit(ev) {
                        self.send(Cmd::ReleaseAll);
                        self.paste_clipboard();
                        continue;
                    }
                    if *key == Key::F12 && *pressed && modifiers.ctrl && modifiers.shift {
                        self.set_capture_why(ctx, false, "atajo Ctrl+Shift+F12 (evento)");
                        return;
                    }
                    if *repeat {
                        continue; // el autorepetido lo hace el servidor
                    }
                    // Vía de respaldo por eventos de ventana: el hook traga las teclas que procesa, así que lo que llega
                    // aquí no pasó por él (hook roto o sin eventos). `claim` evita duplicados.
                    if let Some(u) = egui_hid(physical_key.unwrap_or(*key)) {
                        if !hook::claim(u, *pressed) {
                            continue;
                        }
                        dlog::bump(&KEYS);
                        dlog!("evento ventana -> Key usage={u:#04x} down={pressed}");
                        self.send(Cmd::Key { usage: u, down: *pressed });
                    }
                }
                egui::Event::Text(_) | egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_) => {}
                egui::Event::PointerMoved(p) if !rel => {
                    if img.contains(*p) || self.held != 0 {
                        pend_abs = Some(self.abs_at(*p, img)); // último valor gana; se envía una vez por fotograma
                    }
                }
                egui::Event::MouseMoved(d) if rel => {
                    self.rel_acc += *d;
                    let (dx, dy) = (self.rel_acc.x.trunc(), self.rel_acc.y.trunc());
                    self.rel_acc -= Vec2::new(dx, dy);
                    pend_rel.0 += dx as i64;
                    pend_rel.1 += dy as i64;
                }
                egui::Event::PointerButton { pos, button, pressed, .. } => {
                    let (name, bit) = match button {
                        PointerButton::Primary => ("left", 1u8),
                        PointerButton::Secondary => ("right", 2),
                        PointerButton::Middle => ("middle", 4),
                        _ => continue,
                    };
                    if *pressed && !rel && !img.contains(*pos) {
                        continue; // clic fuera del vídeo (barras): no es para el servidor
                    }
                    if *pressed {
                        self.held |= bit;
                    } else if self.held & bit == 0 {
                        continue;
                    } else {
                        self.held &= !bit;
                    }
                    if !rel {
                        let (x, y) = self.abs_at(*pos, img);
                        dlog!("botón {name} {} abs ({x},{y}) vídeo={:?}", if *pressed { "down" } else { "up" }, self.vsize);
                        self.send(Cmd::MouseAbs { x, y });
                    } else {
                        dlog!("botón {name} {} rel", if *pressed { "down" } else { "up" });
                    }
                    dlog::bump(&BUTTONS);
                    self.send(Cmd::Button { name, down: *pressed, rel });
                }
                egui::Event::MouseWheel { unit, delta, .. } if hovered_video || rel => {
                    self.wheel_acc += match unit {
                        egui::MouseWheelUnit::Line => delta.y,
                        egui::MouseWheelUnit::Page => delta.y * 10.0,
                        egui::MouseWheelUnit::Point => delta.y / 40.0,
                    };
                    let n = self.wheel_acc.trunc();
                    if n != 0.0 {
                        self.wheel_acc -= n;
                        self.send(Cmd::Wheel { amount: n as i64, rel });
                    }
                }
                _ => {}
            }
        }
        self.flush_mouse(&mut pend_abs, &mut pend_rel);
        // modificadores por diferencia de estado de la ventana (con hook sanos no hay cambios que ver)
        {
            let m = ctx.input(|i| i.modifiers);
            let p = self.mods_prev;
            for (now, before, usage) in [
                (m.ctrl, p.ctrl, 0xE0u8),
                (m.shift, p.shift, 0xE1),
                (m.alt, p.alt, 0xE2),
                (m.mac_cmd, p.mac_cmd, 0xE3),
            ] {
                if now != before && hook::claim(usage, now) {
                    dlog::bump(&KEYS);
                    dlog!("modificador ventana usage={usage:#04x} down={now}");
                    self.send(Cmd::Key { usage, down: now });
                }
            }
            self.mods_prev = m;
        }
    }
}

/// Posición del puntero sobre el rectángulo del vídeo -> 0..32767 (resolución `vsize`; si aún no hay vídeo, la del rectángulo).
/// `area`: zona del cuadro con imagen (sin franjas negras); el 0..32767 se reparte solo sobre ella.
fn map_abs(pos: Pos2, img: Rect, vsize: (u32, u32), area: riotkvm_video::bars::Area) -> (i64, i64) {
    let (vw, vh) = if vsize.0 > 1 { (vsize.0 as i64, vsize.1 as i64) } else { (img.width() as i64, img.height() as i64) };
    let px = (pos.x - img.min.x) / img.width().max(1.0) * vw as f32;
    let py = (pos.y - img.min.y) / img.height().max(1.0) * vh as f32;
    let area = if area[2] > area[0] && area[3] > area[1] && area[2] as i64 <= vw && area[3] as i64 <= vh { area } else { [0, 0, vw as u32, vh as u32] };
    let (x, y, aw, ah) = riotkvm_video::bars::to_area(px as f64, py as f64, area);
    abs_from_pixels(x, y, (aw as i64).max(2), (ah as i64).max(2)).unwrap_or((0, 0))
}

fn egui_hid(key: Key) -> Option<u8> {
    let n = format!("{key:?}");
    let b = n.as_bytes();
    Some(match n.as_str() {
        _ if b.len() == 1 && b[0].is_ascii_uppercase() => 0x04 + (b[0] - b'A'),
        "Num0" => 0x27,
        _ if n.starts_with("Num") && b.len() == 4 && b[3].is_ascii_digit() => 0x1E + (b[3] - b'1'),
        _ if n.starts_with('F') && n[1..].parse::<u8>().map(|v| (1..=12).contains(&v)).unwrap_or(false) => 0x3A + n[1..].parse::<u8>().unwrap() - 1,
        "Enter" => 0x28,
        "Escape" => 0x29,
        "Backspace" => 0x2A,
        "Tab" => 0x2B,
        "Space" => 0x2C,
        "Minus" => 0x2D,
        "Equals" => 0x2E,
        "OpenBracket" => 0x2F,
        "CloseBracket" => 0x30,
        "Backslash" => 0x31,
        "Semicolon" => 0x33,
        "Quote" => 0x34,
        "Backtick" => 0x35,
        "Comma" => 0x36,
        "Period" => 0x37,
        "Slash" => 0x38,
        "Insert" => 0x49,
        "Home" => 0x4A,
        "PageUp" => 0x4B,
        "Delete" => 0x4C,
        "End" => 0x4D,
        "PageDown" => 0x4E,
        "ArrowRight" => 0x4F,
        "ArrowLeft" => 0x50,
        "ArrowDown" => 0x51,
        "ArrowUp" => 0x52,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abs_mapping_corners_and_center() {
        // vídeo 1920x1080 mostrado escalado en un rectángulo 960x540 situado en (100, 50)
        let img = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(960.0, 540.0));
        assert_eq!(map_abs(Pos2::new(100.0, 50.0), img, (1920, 1080), [0, 0, 1920, 1080]), (0, 0));
        assert_eq!(map_abs(Pos2::new(1060.0, 590.0), img, (1920, 1080), [0, 0, 1920, 1080]), (32767, 32767));
        let (cx, cy) = map_abs(Pos2::new(580.0, 320.0), img, (1920, 1080), [0, 0, 1920, 1080]);
        assert!((cx - 16384).abs() <= 20 && (cy - 16384).abs() <= 20, "{cx},{cy}");
        // fuera del rectángulo se satura
        assert_eq!(map_abs(Pos2::new(0.0, 0.0), img, (1920, 1080), [0, 0, 1920, 1080]), (0, 0));
        assert_eq!(map_abs(Pos2::new(5000.0, 5000.0), img, (1920, 1080), [0, 0, 1920, 1080]), (32767, 32767));
        // con franjas negras a los lados (16:10 en 16:9), el borde de la imagen es el borde de la pantalla
        let bars = [96, 0, 1824, 1080];
        assert_eq!(map_abs(Pos2::new(100.0 + 48.0, 50.0), img, (1920, 1080), bars), (0, 0));
        assert_eq!(map_abs(Pos2::new(1060.0 - 48.0, 590.0), img, (1920, 1080), bars), (32767, 32767));
        assert_eq!(map_abs(Pos2::new(101.0, 50.0), img, (1920, 1080), bars).0, 0);
    }

    #[test]
    fn egui_key_names() {
        assert_eq!(egui_hid(Key::A), Some(0x04));
        assert_eq!(egui_hid(Key::Z), Some(0x1D));
        assert_eq!(egui_hid(Key::Num1), Some(0x1E));
        assert_eq!(egui_hid(Key::Num0), Some(0x27));
        assert_eq!(egui_hid(Key::F5), Some(0x3E));
        assert_eq!(egui_hid(Key::ArrowUp), Some(0x52));
        assert_eq!(egui_hid(Key::Delete), Some(0x4C));
    }
}
