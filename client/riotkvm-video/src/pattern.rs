//! Patrón de prueba generado: barras de color, rejilla con esquinas marcadas (para comprobar el
//! mapeo de ratón) y un cuadro móvil + contador binario de cuadro (para medir latencia/pérdidas).

use crate::{Frame, Latest, Mode};
use std::time::{Duration, Instant};

/// Fondo fijo del patrón (barras, degradado, rejilla y esquinas): no cambia entre cuadros, así que se calcula una
/// vez y cada cuadro solo lo copia y pinta encima lo que se mueve ([`overlay`]).
pub fn background(w: usize, h: usize) -> Vec<u8> {
    const BARS: [[u8; 3]; 8] = [
        [235, 235, 235],
        [235, 235, 16],
        [16, 235, 235],
        [16, 235, 16],
        [235, 16, 235],
        [235, 16, 16],
        [16, 16, 235],
        [16, 16, 16],
    ];
    let mut buf = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let mut c = if y < h / 3 {
                BARS[x * 8 / w]
            } else {
                let g = (40 + (x * 60 / w)) as u8;
                [g, g, g.saturating_add(10)]
            };
            if x % 100 == 0 || y % 100 == 0 {
                c = [200, 200, 60];
            }
            buf[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    // esquinas: rojo (sup-izq), verde (sup-dcha), azul (inf-izq), blanco (inf-dcha)
    let m = 24.min(w / 8).min(h / 8);
    for (cx, cy, c) in [(0, 0, [255, 0, 0]), (w - m, 0, [0, 255, 0]), (0, h - m, [0, 0, 255]), (w - m, h - m, [255, 255, 255])] {
        fill(&mut buf, w, cx..cx + m, cy..cy + m, [c[0], c[1], c[2], 255]);
    }
    buf
}

/// Lo que cambia en cada cuadro: el cuadro móvil y el contador binario.
pub fn overlay(buf: &mut [u8], w: usize, h: usize, seq: u64) {
    // cuadro móvil
    let bx = (seq as usize * 6) % (w.saturating_sub(60).max(1));
    let by = h / 2;
    fill(buf, w, bx..(bx + 60).min(w), by..(by + 60).min(h), [255, 128, 0, 255]);
    // contador binario (32 bits) bajo las barras, celdas de 12 px
    for bit in 0..32usize {
        let v = if (seq >> bit) & 1 == 1 { 255 } else { 0 };
        let x0 = w.saturating_sub(12 * 33) + bit * 12;
        fill(buf, w, x0..(x0 + 10).min(w), (h / 3 + 4)..(h / 3 + 16).min(h), [v, v, v, 255]);
    }
}

/// Rellena un rectángulo de un color, fila a fila.
fn fill(buf: &mut [u8], w: usize, xs: std::ops::Range<usize>, ys: std::ops::Range<usize>, c: [u8; 4]) {
    if xs.is_empty() {
        return;
    }
    for y in ys {
        let row = &mut buf[(y * w + xs.start) * 4..(y * w + xs.end) * 4];
        row.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&c));
    }
}

/// Un cuadro completo del patrón (calcula el fondo: en bucle, mejor [`background`] una vez y [`overlay`]).
pub fn render(buf: &mut [u8], w: usize, h: usize, seq: u64) {
    buf.copy_from_slice(&background(w, h));
    overlay(buf, w, h, seq);
}

pub fn run(mode: &Mode, latest: &Latest) -> Result<(), String> {
    run_for(mode, latest, Duration::from_secs(u64::MAX / 4))
}

pub fn run_for(mode: &Mode, latest: &Latest, dur: Duration) -> Result<(), String> {
    let end = Instant::now() + dur;
    let (w, h) = (mode.w.min(1280) as usize, mode.h.min(720) as usize);
    let period = Duration::from_secs_f64(1.0 / mode.fps.max(1) as f64);
    latest.set_info(format!("patrón {w}x{h}@{}", mode.fps));
    let mut next = Instant::now();
    let mut seq = 0u64;
    // (pruebas) RIOTKVM_PATTERN=black: señal sin imagen, como una BIOS que la capturadora no muestra
    let black = std::env::var("RIOTKVM_PATTERN").is_ok_and(|v| v == "black");
    let bg = if black { Vec::new() } else { background(w, h) };
    while !latest.stopped() && Instant::now() < end {
        let mut rgba = latest.buffer(w * h * 4); // `render` y el relleno negro escriben todos los píxeles
        if black {
            rgba.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[6, 6, 6, 255]));
        } else {
            rgba.copy_from_slice(&bg);
            overlay(&mut rgba, w, h, seq);
        }
        latest.publish(Frame { w: w as u32, h: h as u32, rgba, seq, arrived: Instant::now(), decode: Duration::ZERO });
        seq += 1;
        next += period;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// El patrón tal como se pintaba antes de separar fondo y parte móvil, píxel a píxel.
    fn reference(buf: &mut [u8], w: usize, h: usize, seq: u64) {
        const BARS: [[u8; 3]; 8] = [[235, 235, 235], [235, 235, 16], [16, 235, 235], [16, 235, 16], [235, 16, 235], [235, 16, 16], [16, 16, 235], [16, 16, 16]];
        let mut px = |x: usize, y: usize, c: [u8; 4]| buf[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&c);
        for y in 0..h {
            for x in 0..w {
                let mut c = if y < h / 3 {
                    BARS[x * 8 / w]
                } else {
                    let g = (40 + (x * 60 / w)) as u8;
                    [g, g, g.saturating_add(10)]
                };
                if x % 100 == 0 || y % 100 == 0 {
                    c = [200, 200, 60];
                }
                px(x, y, [c[0], c[1], c[2], 255]);
            }
        }
        let m = 24.min(w / 8).min(h / 8);
        for (cx, cy, c) in [(0, 0, [255, 0, 0]), (w - m, 0, [0, 255, 0]), (0, h - m, [0, 0, 255]), (w - m, h - m, [255, 255, 255])] {
            for y in cy..cy + m {
                for x in cx..cx + m {
                    px(x, y, [c[0], c[1], c[2], 255]);
                }
            }
        }
        let bx = (seq as usize * 6) % (w.saturating_sub(60).max(1));
        for y in h / 2..(h / 2 + 60).min(h) {
            for x in bx..(bx + 60).min(w) {
                px(x, y, [255, 128, 0, 255]);
            }
        }
        for bit in 0..32usize {
            let v = if (seq >> bit) & 1 == 1 { 255 } else { 0 };
            let x0 = w.saturating_sub(12 * 33) + bit * 12;
            for y in (h / 3 + 4)..(h / 3 + 16).min(h) {
                for x in x0..(x0 + 10).min(w) {
                    px(x, y, [v, v, v, 255]);
                }
            }
        }
    }

    #[test]
    fn cached_background_matches_full_render() {
        for (w, h) in [(1280, 720), (640, 480), (320, 200), (64, 48)] {
            let bg = background(w, h);
            for seq in [0u64, 1, 7, 213, 0xDEAD_BEEF] {
                let mut want = vec![0u8; w * h * 4];
                reference(&mut want, w, h, seq);
                let mut got = bg.clone();
                overlay(&mut got, w, h, seq);
                assert!(got == want, "{w}x{h} seq {seq}");
            }
        }
    }
}
