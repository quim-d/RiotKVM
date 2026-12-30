//! Trabajos largos de la sesión: combinaciones, repetición (BIOS) y pegado por lotes. Siempre sueltan todo al acabar.

use super::{is_link_error, Event, PasteJob};
use crate::error::{Error, Result};
use crate::input::Kvm;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn nap(ms: u64, cancel: &AtomicBool) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(ms) && !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(ms.clamp(1, 10)));
    }
}

fn first_chars(bad: &[char], n: usize) -> String {
    let mut seen: Vec<char> = Vec::new();
    for c in bad {
        if !seen.contains(c) {
            seen.push(*c);
        }
        if seen.len() >= n {
            break;
        }
    }
    seen.iter().map(|c| if c.is_control() { format!("U+{:04X}", *c as u32) } else { c.to_string() }).collect::<Vec<_>>().join(" ")
}

/// Pulsa combinaciones una tras otra y SIEMPRE suelta todo al final (también si falla una).
pub(super) fn keys_run(k: &mut Kvm, text: &str, emit: &dyn Fn(Event)) -> Result<()> {
    let mut err: Option<Error> = None;
    for combo in text.split_whitespace() {
        if let Err(e) = k.press(combo, 0.05) {
            err = Some(e);
            break;
        }
    }
    let rel = k.release_all().and_then(|_| k.flush());
    if let Some(e) = &err {
        if is_link_error(e) {
            return Err(e.clone());
        }
    }
    emit(Event::JobDone { label: "teclas".into(), summary: format!("enviado: {}", text.trim()), error: err.as_ref().map(|e| e.message().to_string()), cancelled: false });
    rel
}

/// Repite una combinación (Supr/F2...) hasta `secs` o cancelación; suelta todo al acabar.
pub(super) fn repeat_run(k: &mut Kvm, combo: &str, interval_ms: u32, secs: f32, cancel: &AtomicBool, emit: &dyn Fn(Event)) -> Result<()> {
    cancel.store(false, Ordering::Relaxed);
    let interval = interval_ms.max(10) as u64;
    let total = ((secs.max(0.1) as f64 * 1000.0) / interval as f64).ceil() as usize;
    let (t0, mut n, mut last_emit) = (Instant::now(), 0usize, Instant::now());
    let mut err: Option<Error> = None;
    while n < total && !cancel.load(Ordering::Relaxed) {
        if let Err(e) = k.press(combo, 0.02) {
            err = Some(e);
            break;
        }
        n += 1;
        if last_emit.elapsed() > Duration::from_millis(200) {
            last_emit = Instant::now();
            emit(Event::Job { label: format!("repetir {combo}"), done: n, total });
        }
        nap(interval, cancel);
    }
    let cancelled = cancel.swap(false, Ordering::Relaxed);
    let rel = k.release_all().and_then(|_| k.flush());
    if let Some(e) = &err {
        if is_link_error(e) {
            return Err(e.clone());
        }
    }
    emit(Event::JobDone {
        label: "repetir".into(),
        summary: format!("{combo} x{n} en {:.1} s{}", t0.elapsed().as_secs_f64(), if cancelled { " (parado)" } else { "" }),
        error: err.map(|e| e.message().to_string()),
        cancelled,
    });
    rel
}

/// Teclea el texto por lotes: envía un lote pequeño, espera a que el enlace lo acepte, deja pasar el tiempo configurado y
/// comprueba si el dongle contestó ERR. `err busy` (informe perdido) -> suelta todo y REINTENTA el lote con más pausa
/// (puede duplicar un carácter del lote, nunca se pierde en silencio); cualquier otro ERR (sin host, sin HID...) aborta.
pub(super) fn paste_run(k: &mut Kvm, job: PasteJob, cancel: &AtomicBool, emit: &dyn Fn(Event)) -> Result<()> {
    cancel.store(false, Ordering::Relaxed);
    let t0 = Instant::now();
    let layout = match crate::layouts::get_layout(&job.layout) {
        Ok(l) => l,
        Err(e) => {
            emit(Event::JobDone { label: "pegar".into(), summary: String::new(), error: Some(e.message().to_string()), cancelled: false });
            return Ok(());
        }
    };
    let (strokes, bad) = layout.text_strokes_lossy(&job.text);
    let total = strokes.len();
    const CHUNK: usize = 4;
    let (mut done, mut retries, mut delay) = (0usize, 0u32, job.per_key_ms as u64);
    let mut last_emit = Instant::now();
    let mut failure: Option<String> = None;
    let mut cancelled = false;
    while done < total {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let end = (done + CHUNK).min(total);
        let mut res: Result<()> = Ok(());
        for (usage, mods) in &strokes[done..end] {
            if let Err(e) = k.tap(*usage, *mods) {
                res = Err(e);
                break;
            }
        }
        if res.is_ok() {
            res = k.t.flush();
        }
        if res.is_ok() {
            nap(delay * (end - done) as u64, cancel);
            res = k.t.poll_error();
        }
        match res {
            Ok(()) => {
                done = end;
                if last_emit.elapsed() > Duration::from_millis(100) {
                    last_emit = Instant::now();
                    emit(Event::Job { label: "pegar".into(), done, total });
                }
            }
            Err(e) if is_link_error(&e) => {
                let _ = k.release_all();
                return Err(e);
            }
            Err(e) if e.message().to_lowercase().contains("busy") && retries < 15 => {
                retries += 1;
                delay = (delay * 2).clamp(5, 40);
                let _ = k.release_all();
                let _ = k.flush();
                nap(30, cancel);
            }
            Err(e) => {
                failure = Some(e.message().to_string());
                break;
            }
        }
    }
    if failure.is_none() && !cancelled {
        failure = k.t.confirm().err().map(|e| e.message().to_string());
    }
    let _ = k.release_all();
    let _ = k.flush();
    let mut summary = format!("{} caracteres en {:.1} s", job.text.chars().count(), t0.elapsed().as_secs_f64());
    if retries > 0 {
        summary.push_str(&format!(", {retries} reintentos por dongle ocupado"));
    }
    if !bad.is_empty() {
        summary.push_str(&format!(", {} NO representables en el layout {} (saltados): {}", bad.len(), layout.name, first_chars(&bad, 8)));
    }
    if cancelled {
        summary.push_str(&format!(" (cancelado a las {done}/{total} pulsaciones)"));
    }
    emit(Event::JobDone { label: "pegar".into(), summary, error: failure, cancelled });
    Ok(())
}

