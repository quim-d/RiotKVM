//! Control de alto nivel: teclado y ratón sobre un `Transport`.
//!
//! Ruta de entrada sin colas propias: cada acción se traduce a órdenes y se envía sin esperar
//! el `ok` (`wait=false`), con un `flush` al final de la acción (desactivable con `auto_flush`
//! para la GUI, que no debe bloquear el hilo de entrada).

use crate::error::{usage, Error, Result};
use crate::keys::{mods_to_usages, parse_combo};
use crate::layouts::{get_layout, Layout};
use crate::protocol as P;
use crate::transport::{Confirm, Transport};
use std::time::Duration;

pub fn button_mask(name: &str) -> Result<u8> {
    match name.to_lowercase().as_str() {
        "left" | "l" => Ok(P::BTN_LEFT),
        "right" | "r" => Ok(P::BTN_RIGHT),
        "middle" | "m" => Ok(P::BTN_MIDDLE),
        _ => usage(format!("botón desconocido {}; usa left, right o middle", crate::error::pyrepr(name))),
    }
}

/// Posición en el vídeo mostrado (px, py) -> coordenadas absolutas 0..32767.
pub fn abs_from_pixels(px: f64, py: f64, width: i64, height: i64) -> Result<(i64, i64)> {
    if width < 2 || height < 2 {
        return usage("resolución inválida");
    }
    let f = |p: f64, n: i64| -> i64 {
        (p.max(0.0).min((n - 1) as f64) / (n - 1) as f64 * P::ABS_MAX as f64).round_ties_even() as i64
    };
    Ok((f(px, width), f(py, height)))
}

pub fn parse_screen(text: &str) -> Result<(i64, i64)> {
    let bad = || Error::Usage(format!("--screen debe ser ANCHOxALTO (p. ej. 1920x1080), no {}", crate::error::pyrepr(text)));
    let lower = text.to_lowercase();
    let mut it = lower.split('x');
    let (Some(w), Some(h), None) = (it.next(), it.next(), it.next()) else { return Err(bad()) };
    Ok((w.trim().parse().map_err(|_| bad())?, h.trim().parse().map_err(|_| bad())?))
}

/// Pausa entre caracteres por defecto (CLI, macros, MCP). Con 0 algunos programas pierden letras aunque el dongle las
/// entregue todas: campos de contraseña, instaladores y consolas lentas.
pub const DEFAULT_DELAY: f64 = 0.04;
/// Tope de cualquier pausa o espera pedida por el usuario (s).
pub const MAX_SECS: f64 = 86_400.0;
/// Caracteres entre confirmaciones: si algo falla se sabe por dónde iba con este margen.
const CONFIRM_EVERY: usize = 16;
/// Entre mover el puntero y pulsar, y lo que dura un clic.
const CLICK_GAP: f64 = 0.03;

/// Segundos válidos: número finito entre 0 y [`MAX_SECS`].
pub fn check_secs(v: f64, what: &str) -> Result<f64> {
    if v.is_finite() && (0.0..=MAX_SECS).contains(&v) {
        Ok(v)
    } else {
        usage(format!("{what}={v} no es un tiempo válido: segundos entre 0 y {MAX_SECS}"))
    }
}

/// Resultado de teclear un texto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Typed {
    /// Caracteres tecleados en esta llamada.
    pub chars: usize,
    pub confirm: Confirm,
}

pub struct Kvm {
    pub t: Box<dyn Transport>,
    pub layout: &'static Layout,
    sleep: Box<dyn FnMut(Duration) + Send>,
    /// Máscara de botones mantenidos (modo actual).
    pub buttons: u8,
    pub abs_pos: (i64, i64),
    /// El puntero acaba de moverse: el próximo botón espera un poco para caer en el sitio nuevo.
    moved: bool,
    /// `flush` tras cada acción (CLI). La GUI lo desactiva y llama a `flush()` cuando le conviene.
    pub auto_flush: bool,
    /// Temporizadores de 1 ms (pausas entre teclas) solo mientras hay un dongle que manejar.
    _timer: crate::rt::FineTimer,
}

impl Kvm {
    pub fn new(t: Box<dyn Transport>, layout: &str) -> Result<Kvm> {
        Ok(Kvm {
            t,
            layout: get_layout(layout)?,
            sleep: Box::new(std::thread::sleep),
            buttons: 0,
            abs_pos: (P::ABS_MAX / 2, P::ABS_MAX / 2),
            moved: false,
            auto_flush: true,
            _timer: crate::rt::FineTimer::new(),
        })
    }

    /// Cambia la distribución del teclado del servidor (nombre o alias).
    pub fn set_layout(&mut self, name: &str) -> Result<()> {
        self.layout = get_layout(name)?;
        Ok(())
    }

    pub fn set_sleep(&mut self, f: impl FnMut(Duration) + Send + 'static) {
        self.sleep = Box::new(f);
    }

    pub fn sleep(&mut self, secs: f64) {
        if secs > 0.0 && secs.is_finite() {
            (self.sleep)(Duration::from_secs_f64(secs.min(MAX_SECS)));
        }
    }

    // ---------- bajo nivel ----------
    fn send(&mut self, line: Result<String>) -> Result<()> {
        self.t.send(&line?, false)?;
        Ok(())
    }

    fn done(&mut self) -> Result<()> {
        if self.auto_flush {
            self.t.flush()
        } else {
            Ok(())
        }
    }

    pub fn flush(&mut self) -> Result<()> {
        self.t.flush()
    }

    pub fn raw(&mut self, line: &str) -> Result<String> {
        Ok(self.t.send(line, true)?.unwrap_or_default())
    }

    pub fn info(&mut self) -> Result<String> {
        self.raw(&P::info())
    }

    /// Propietarios del dongle (BLE proto 2, autenticado).
    pub fn owners(&mut self) -> Result<Vec<crate::sec::Owner>> {
        Ok(crate::sec::parse_owners(&self.raw("owners")?))
    }

    /// Versión del firmware según `info` (CDC o BLE). `Ok(None)` si el firmware no la publica en semver
    /// (p. ej. `fw=etapa2` de firmwares anteriores al versionado, o el mock CDC).
    pub fn fw_version(&mut self) -> Result<Option<crate::FwVersion>> {
        Ok(crate::FwVersion::from_info_reply(&self.info()?))
    }

    /// Cambia la luz del dongle (firmware 1.2.0+; persistente en el dongle). Serie: espera el `ok`; BLE: SET_LED sin
    /// respuesta, y los errores (rango, firmware viejo) llegan por ERR al vaciar. Firmware viejo -> [`crate::led::UNSUPPORTED`].
    pub fn set_led(&mut self, led: crate::Led) -> Result<()> {
        self.raw(&led.cmd())?;
        self.t.flush()
    }

    /// Ajuste actual de la luz según `info` (`led=`). `Ok(None)` = el firmware no admite control de la luz.
    pub fn led(&mut self) -> Result<Option<crate::Led>> {
        Ok(crate::Led::from_info_reply(&self.info()?))
    }

    /// Nombre del dongle según `info`. `Ok(None)` = el firmware no admite renombrar (anterior a 1.3.0).
    pub fn dongle_name(&mut self) -> Result<Option<String>> {
        Ok(crate::name::renameable(&self.info()?))
    }

    /// Renombra el dongle (firmware 1.3.0+; persistente; el BLE re-anuncia con el nombre nuevo sin reiniciar). Valida el
    /// nombre y comprueba antes con `info` que el firmware lo admita ([`crate::name::UNSUPPORTED`] si no). Serie: espera
    /// el `ok`; BLE: SET_NAME sin respuesta, y los errores llegan por ERR al vaciar. Devuelve el nombre ya normalizado.
    pub fn set_name(&mut self, name: &str) -> Result<String> {
        let n = crate::name::validate(name)?;
        if self.dongle_name()?.is_none() {
            return Err(crate::Error::Device(crate::name::UNSUPPORTED.into()));
        }
        self.raw(&crate::name::cmd(&n))?;
        self.t.flush()?;
        Ok(n)
    }

    /// Contadores del dongle (dos líneas: HID y SD) o `reset`.
    pub fn stats(&mut self, reset: bool) -> Result<String> {
        self.raw(&P::stats(reset))
    }

    pub fn status(&mut self) -> Result<serde_json::Map<String, serde_json::Value>> {
        let r = self.raw(&P::status())?;
        P::parse_status(&r)
    }

    // ---------- teclado ----------
    pub fn key_down(&mut self, usage: i64) -> Result<()> {
        self.send(P::key_down(usage))?;
        self.done()
    }

    pub fn key_up(&mut self, usage: i64) -> Result<()> {
        self.send(P::key_up(usage))?;
        self.done()
    }

    pub fn release_all(&mut self) -> Result<()> {
        // soltar borra la cola de los firmwares anteriores a 1.4.0: antes hay que dejar salir lo pendiente
        let before = if self.auto_flush { self.t.confirm().map(|_| ()) } else { Ok(()) };
        self.release_now().and(before)
    }

    fn release_now(&mut self) -> Result<()> {
        self.send(Ok(P::release_all_keys()))?;
        self.send(P::buttons_rel(0))?;
        self.send(P::buttons_abs(0))?;
        self.buttons = 0;
        self.done()
    }

    pub fn tap(&mut self, usage: u16, mods: u8) -> Result<()> {
        let mu = mods_to_usages(mods);
        for m in &mu {
            self.send(P::key_down(*m as i64))?;
        }
        self.send(P::key_down(usage as i64))?;
        self.send(P::key_up(usage as i64))?;
        for m in mu.iter().rev() {
            self.send(P::key_up(*m as i64))?;
        }
        Ok(())
    }

    /// Escribe `text` con el layout del destino (vía kd/ku, no con `type` del firmware).
    pub fn type_text(&mut self, text: &str, delay: f64) -> Result<()> {
        self.type_from(text, delay, 0).map(|_| ())
    }

    /// Como `type_text`, saltando los `from` primeros caracteres (para reanudar), y confirmando por bloques. Si falla, el
    /// error dice cuántos caracteres están confirmados: a partir de ahí no se sabe, y nunca se sigue tecleando.
    pub fn type_from(&mut self, text: &str, delay: f64, from: usize) -> Result<Typed> {
        let delay = check_secs(delay, "delay")?;
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut chars = Vec::new();
        for ch in text.chars() {
            chars.push(self.layout.strokes(ch)?); // valida todo antes de enviar nada
        }
        let total = chars.len();
        if from > total {
            return usage(format!("no se puede empezar en el carácter {from}: el texto tiene {total}"));
        }
        self.t.annotate(&format!("escribir {} caracteres", total - from));
        let mut ok = from; // confirmados
        let mut confirm = Confirm::Dongle;
        while ok < total {
            // un Enter siempre abre bloque: no se pulsa hasta que la línea anterior está confirmada
            let rest = &chars[ok..];
            let len = (1..rest.len().min(CONFIRM_EVERY)).find(|&i| rest[i].iter().any(|s| s.0 == 0x28)).unwrap_or(rest.len().min(CONFIRM_EVERY));
            let (block, sent) = (&rest[..len], ok + len);
            let r = (|| -> Result<Confirm> {
                for strokes in block {
                    for (usage, mods) in strokes {
                        self.tap(*usage, *mods)?;
                        if delay > 0.0 {
                            self.t.flush()?;
                            self.sleep(delay);
                        }
                    }
                }
                self.t.confirm()
            })();
            match r {
                Ok(c) => confirm = c,
                Err(e) => {
                    let _ = self.release_now().and_then(|_| self.t.flush());
                    return Err(e.with_message(format!("{}. Confirmados {ok} de {total} caracteres; de los {} siguientes no se sabe cuáles han llegado", e.message(), sent - ok)));
                }
            }
            ok = sent;
        }
        Ok(Typed { chars: total - from, confirm })
    }

    /// `type` nativo del dongle (layout US fijo en el firmware, una línea por orden). Solo pulsa Enter donde `text` tiene
    /// un salto de línea. Valida antes los caracteres, igual por serie que por BLE.
    pub fn type_text_firmware(&mut self, text: &str) -> Result<()> {
        let norm = text.replace("\r\n", "\n").replace('\r', "\n");
        get_layout("us")?.text_strokes(&norm)?;
        self.t.annotate(&format!("escribir {} caracteres (type del firmware)", norm.chars().count()));
        for (i, line) in norm.split('\n').enumerate() {
            if i > 0 {
                self.send(P::key_down(0x28))?;
                self.send(P::key_up(0x28))?;
            }
            // el firmware admite 255 bytes por línea (con "type "); tras validar, todo es ASCII
            for chunk in line.as_bytes().chunks(P::TYPE_CHUNK) {
                self.send(P::type_text(std::str::from_utf8(chunk).unwrap_or_default()))?;
            }
        }
        self.t.confirm().map(|_| ())
    }

    /// Pulsa y suelta una combinación (`ctrl+alt+del`). Libera siempre al acabar.
    pub fn press(&mut self, combo: &str, hold: f64) -> Result<()> {
        let hold = check_secs(hold, "hold")?;
        let keys = parse_combo(combo, self.layout)?;
        self.t.annotate(&if combo.chars().count() > 1 { format!("tecla {combo}") } else { "una tecla suelta".into() });
        let mut downs: Vec<u16> = Vec::new();
        let r = (|| -> Result<()> {
            for (usage, mods) in keys {
                for m in mods_to_usages(mods) {
                    if !downs.contains(&m) {
                        self.send(P::key_down(m as i64))?;
                        downs.push(m);
                    }
                }
                if !downs.contains(&usage) {
                    self.send(P::key_down(usage as i64))?;
                    downs.push(usage);
                }
            }
            self.t.flush()?;
            self.sleep(hold);
            Ok(())
        })();
        for u in downs.iter().rev() {
            let _ = self.send(P::key_up(*u as i64));
        }
        let f = self.t.flush();
        r.and(f)
    }

    pub fn key_down_name(&mut self, combo: &str) -> Result<()> {
        self.t.annotate(&if combo.chars().count() > 1 { format!("mantener {combo}") } else { "mantener una tecla".into() });
        for (usage, mods) in parse_combo(combo, self.layout)? {
            for m in mods_to_usages(mods) {
                self.send(P::key_down(m as i64))?;
            }
            self.send(P::key_down(usage as i64))?;
        }
        self.t.flush()
    }

    pub fn key_up_name(&mut self, combo: &str) -> Result<()> {
        for (usage, mods) in parse_combo(combo, self.layout)?.into_iter().rev() {
            self.send(P::key_up(usage as i64))?;
            for m in mods_to_usages(mods).into_iter().rev() {
                self.send(P::key_up(m as i64))?;
            }
        }
        self.t.flush()
    }

    // ---------- ratón ----------
    /// Movimiento relativo; trocea en pasos de ±127 (el informe HID es int8).
    pub fn move_rel(&mut self, dx: i64, dy: i64, wheel: i64) -> Result<()> {
        let (mut dx, mut dy, mut wheel) = (dx, dy, wheel);
        while dx != 0 || dy != 0 || wheel != 0 {
            let (sx, sy, sw) = (dx.clamp(-127, 127), dy.clamp(-127, 127), wheel.clamp(-127, 127));
            self.send(P::mouse_rel(sx, sy, sw))?;
            dx -= sx;
            dy -= sy;
            wheel -= sw;
        }
        self.done()
    }

    pub fn move_abs(&mut self, x: i64, y: i64) -> Result<()> {
        self.send(P::mouse_abs(x, y, 0))?;
        self.moved = true;
        self.abs_pos = (x, y);
        self.done()
    }

    pub fn move_px(&mut self, px: f64, py: f64, width: i64, height: i64) -> Result<()> {
        let (x, y) = abs_from_pixels(px, py, width, height)?;
        self.move_abs(x, y)
    }

    fn set_buttons(&mut self, mask: u8, relative: bool) -> Result<()> {
        // El firmware anterior a 1.4.0 da prioridad al ratón relativo: un botón enviado justo tras mover podía pulsarse en
        // el sitio VIEJO. La GUI (sin auto_flush) no espera: allí la persona ve dónde está el puntero.
        if std::mem::take(&mut self.moved) && self.auto_flush {
            self.t.flush()?;
            self.sleep(CLICK_GAP);
        }
        self.buttons = mask;
        self.send(if relative { P::buttons_rel(mask as i64) } else { P::buttons_abs(mask as i64) })
    }

    pub fn button_down(&mut self, name: &str, relative: bool) -> Result<()> {
        self.set_buttons(self.buttons | button_mask(name)?, relative)?;
        self.done()
    }

    pub fn button_up(&mut self, name: &str, relative: bool) -> Result<()> {
        self.set_buttons(self.buttons & !button_mask(name)?, relative)?;
        self.done()
    }

    pub fn click(&mut self, name: &str, count: i64, relative: bool, interval: f64) -> Result<()> {
        let mask = button_mask(name)?;
        let interval = check_secs(interval, "interval")?;
        self.t.annotate(&format!("clic {name}{}", if count > 1 { format!(" x{count}") } else { String::new() }));
        let r = (|| -> Result<()> {
            for i in 0..count {
                self.set_buttons(self.buttons | mask, relative)?;
                if self.auto_flush {
                    self.t.flush()?;
                    self.sleep(CLICK_GAP);
                }
                self.set_buttons(self.buttons & !mask, relative)?;
                if interval > 0.0 && i < count - 1 {
                    self.t.flush()?;
                    self.sleep(interval);
                }
            }
            Ok(())
        })();
        let f = self.t.flush();
        r.and(f)
    }

    /// Rueda: positivo = arriba. Trocea en pasos de ±127.
    pub fn scroll(&mut self, amount: i64, relative: bool) -> Result<()> {
        self.t.annotate(&format!("rueda {amount}"));
        let mut amount = amount;
        while amount != 0 {
            let s = amount.clamp(-127, 127);
            let line = if relative { P::mouse_rel(0, 0, s) } else { P::mouse_abs(self.abs_pos.0, self.abs_pos.1, s) };
            self.send(line)?;
            amount -= s;
        }
        self.done()
    }
}

/// Agrupa el movimiento del ratón entre "ticks" (p. ej. un fotograma de la GUI): el relativo se
/// acumula, el absoluto se queda con la última posición. Un `flush_into` por tick -> como mucho
/// una orden de movimiento por tick en vez de una por evento del SO.
#[derive(Debug, Default, Clone)]
pub struct MouseCoalescer {
    dx: i64,
    dy: i64,
    wheel: i64,
    abs: Option<(i64, i64)>,
}

impl MouseCoalescer {
    pub fn add_rel(&mut self, dx: i64, dy: i64) {
        self.dx += dx;
        self.dy += dy;
    }
    pub fn add_wheel(&mut self, w: i64) {
        self.wheel += w;
    }
    pub fn set_abs(&mut self, x: i64, y: i64) {
        self.abs = Some((x, y));
    }
    pub fn is_empty(&self) -> bool {
        self.dx == 0 && self.dy == 0 && self.wheel == 0 && self.abs.is_none()
    }
    /// Envía lo acumulado (sin esperar respuestas si `kvm.auto_flush` es false) y se vacía.
    pub fn flush_into(&mut self, kvm: &mut Kvm) -> Result<()> {
        let s = std::mem::take(self);
        if let Some((x, y)) = s.abs {
            kvm.move_abs(x, y)?;
        }
        if s.dx != 0 || s.dy != 0 || s.wheel != 0 {
            kvm.move_rel(s.dx, s.dy, s.wheel)?;
        }
        Ok(())
    }
}
