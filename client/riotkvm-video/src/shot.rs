//! Capturas para agentes: el cuadro actual con su antigüedad, y esperar a que la pantalla cambie o se quede quieta.
//!
//! [`Tap`] copia los cuadros según llegan, pero solo mientras alguien los pide: la ventana sigue llevándose los suyos.

use crate::{Frame, Latest, Mode, Source};
use image::{imageops::FilterType, RgbaImage};
use riotkvm_core::hub::{Screen, Shot, ShotOpts, WaitOpts};
use riotkvm_core::{Error, Result};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Sin peticiones durante este tiempo se dejan de copiar cuadros (y se apaga la capturadora propia).
const IDLE: Duration = Duration::from_secs(20);
/// Lo que puede tardar en llegar el primer cuadro (la capturadora arranca en 1-3 s).
const FIRST_FRAME: Duration = Duration::from_secs(8);

struct TapState {
    frame: Option<Arc<Frame>>,
    wanted: Option<Instant>,
}

pub struct Tap {
    st: Mutex<TapState>,
    cv: Condvar,
}

impl Tap {
    pub fn new() -> Arc<Tap> {
        Arc::new(Tap { st: Mutex::new(TapState { frame: None, wanted: None }), cv: Condvar::new() })
    }

    /// Lo llama `Latest::publish` con cada cuadro.
    pub(crate) fn put(&self, f: &Frame) {
        let mut g = self.st.lock().unwrap();
        if g.wanted.is_some_and(|t| t.elapsed() < IDLE) {
            g.frame = Some(Arc::new(Frame { w: f.w, h: f.h, rgba: f.rgba.clone(), seq: f.seq, arrived: f.arrived, decode: f.decode }));
            self.cv.notify_all();
        } else {
            g.frame = None;
        }
    }

    /// Cuadro llegado DESPUÉS de `after`, esperando hasta `timeout`.
    pub fn after(&self, after: Instant, timeout: Duration) -> Option<Arc<Frame>> {
        let end = Instant::now() + timeout;
        let mut g = self.st.lock().unwrap();
        loop {
            g.wanted = Some(Instant::now());
            if let Some(f) = g.frame.as_ref().filter(|f| f.arrived > after) {
                return Some(f.clone());
            }
            let left = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
            g = self.cv.wait_timeout(g, left).unwrap().0;
        }
    }

    fn idle(&self) -> bool {
        self.st.lock().unwrap().wanted.is_none_or(|t| t.elapsed() > IDLE)
    }
}

/// Codifica un cuadro (JPEG o PNG), sin las franjas negras de un cambio de proporción y reducido a `max_width`. Sin las
/// franjas, los píxeles de la captura corresponden a la pantalla real del servidor, que es lo que recorre el ratón absoluto.
pub fn encode(f: &Frame, o: &ShotOpts) -> Result<Shot> {
    let bad = |m: String| Error::Transport(format!("captura: {m}"));
    let black = crate::bars::is_black(f.w, f.h, &f.rgba);
    let img = RgbaImage::from_raw(f.w, f.h, f.rgba.clone()).ok_or_else(|| bad("cuadro con tamaño inconsistente".into()))?;
    let mut rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
    let a = crate::bars::active_area(f.w, f.h, &f.rgba);
    if a != [0, 0, f.w, f.h] {
        rgb = image::imageops::crop_imm(&rgb, a[0], a[1], a[2] - a[0], a[3] - a[1]).to_image();
    }
    let (sw, sh) = rgb.dimensions();
    if sw > o.max_width {
        let nh = ((sh as f64 * o.max_width as f64 / sw as f64).round() as u32).max(1);
        rgb = image::imageops::resize(&rgb, o.max_width, nh, FilterType::Triangle);
    }
    let mut buf = std::io::Cursor::new(Vec::new());
    let mime = if o.png {
        rgb.write_to(&mut buf, image::ImageFormat::Png).map_err(|e| bad(e.to_string()))?;
        "image/png"
    } else {
        let (w, h) = rgb.dimensions();
        *buf.get_mut() = jpeg(rgb.as_raw(), w, h, o.quality).map_err(bad)?;
        "image/jpeg"
    };
    Ok(Shot { mime: mime.into(), data: buf.into_inner(), size: rgb.dimensions(), source: (sw, sh), seq: f.seq, age_ms: f.arrived.elapsed().as_millis() as u64, desc: String::new(), black })
}

/// RGB888 -> JPEG con mozjpeg, el mismo códec que decodifica el vídeo (así no hace falta un segundo códec JPEG solo
/// para las capturas). Con los ajustes de libjpeg v6 (tablas estándar, línea base, sin trellis) y 4:4:4, que es lo que
/// hacía el codificador de `image`: misma calidad para el mismo `quality`; los Huffman optimizados solo lo encogen.
fn jpeg(rgb: &[u8], w: u32, h: u32, quality: u8) -> std::result::Result<Vec<u8>, String> {
    // mozjpeg informa de los errores con un pánico (ver `mozjpeg::Compress::new`)
    let r = std::panic::catch_unwind(|| -> std::io::Result<Vec<u8>> {
        let mut c = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
        c.set_fastest_defaults();
        c.set_size(w as usize, h as usize);
        c.set_quality(quality.clamp(1, 100) as f32);
        c.set_chroma_sampling_pixel_sizes((1, 1), (1, 1));
        c.set_optimize_coding(true);
        let mut s = c.start_compress(Vec::with_capacity(rgb.len() / 8))?;
        s.write_scanlines(rgb)?;
        s.finish()
    });
    match r {
        Ok(r) => r.map_err(|e| format!("JPEG: {e}")),
        Err(_) => Err("JPEG: el codificador falló".into()),
    }
}

const GW: usize = 64;
const GH: usize = 36;
/// Diferencia de brillo medio de una casilla para darla por cambiada, y cuántas hacen falta: un cursor que parpadea o el
/// ruido de la capturadora no son un cambio de pantalla.
const CELL_DIFF: i32 = 10;
const CELLS: usize = 4;

/// Resumen de un cuadro: brillo medio de una rejilla de 64x36.
fn grid(f: &Frame) -> Vec<u8> {
    let (w, h) = (f.w as usize, f.h as usize);
    let mut out = vec![0u8; GW * GH];
    for (i, o) in out.iter_mut().enumerate() {
        let (gx, gy) = (i % GW, i / GW);
        let (x0, x1) = (gx * w / GW, ((gx + 1) * w / GW).max(gx * w / GW + 1).min(w));
        let (y0, y1) = (gy * h / GH, ((gy + 1) * h / GH).max(gy * h / GH + 1).min(h));
        let (mut sum, mut n) = (0u32, 0u32);
        for y in (y0..y1).step_by(2) {
            for x in (x0..x1).step_by(2) {
                let p = &f.rgba[(y * w + x) * 4..];
                sum += (p[0] as u32 * 3 + p[1] as u32 * 6 + p[2] as u32) / 10;
                n += 1;
            }
        }
        *o = (sum / n.max(1)) as u8;
    }
    out
}

fn differs(a: &[u8], b: &[u8]) -> bool {
    a.iter().zip(b).filter(|(a, b)| (**a as i32 - **b as i32).abs() > CELL_DIFF).count() >= CELLS
}

/// Espera sobre un [`Tap`]: `change` = hasta que difiera del cuadro inicial; si no, hasta llevar `quiet` s sin cambios.
pub fn wait(tap: &Tap, o: &WaitOpts, cancel: &dyn Fn() -> bool) -> Result<bool> {
    let t0 = Instant::now();
    let end = t0 + Duration::from_secs_f64(o.timeout);
    let quiet = Duration::from_secs_f64(o.quiet);
    let mut base: Option<Vec<u8>> = None;
    let (mut last, mut since) = (t0, Instant::now());
    loop {
        if cancel() {
            return Ok(false);
        }
        let f = tap.after(last, Duration::from_millis(250));
        let now = Instant::now();
        if let Some(f) = f {
            last = f.arrived;
            let g = grid(&f);
            match &base {
                None => {
                    base = Some(g);
                    since = now;
                }
                Some(b) if differs(b, &g) => {
                    if o.change {
                        return Ok(true);
                    }
                    base = Some(g);
                    since = now;
                }
                Some(_) => {}
            }
        } else if base.is_none() && now - t0 > FIRST_FRAME {
            return Err(Error::Transport("no llega vídeo de la capturadora".into()));
        }
        // sin cuadros nuevos no se sabe si está quieta: solo cuenta mientras siguen llegando
        if !o.change && base.is_some() && now - since >= quiet && now - last < Duration::from_secs(1) {
            return Ok(true);
        }
        if now >= end {
            return Ok(false);
        }
    }
}

/// Imágenes de la ventana: los mismos cuadros que ve la persona.
pub struct TapScreen {
    pub tap: Arc<Tap>,
}

fn shot(tap: &Tap, o: &ShotOpts, why: impl Fn() -> String) -> Result<Shot> {
    let from = Instant::now() + Duration::from_millis(o.settle_ms);
    let f = tap.after(from, Duration::from_millis(o.settle_ms) + FIRST_FRAME).ok_or_else(|| Error::Transport(format!("sin vídeo: {}", why())))?;
    encode(&f, o)
}

impl Screen for TapScreen {
    fn shot(&self, o: &ShotOpts) -> Result<Shot> {
        shot(&self.tap, o, || "la ventana de RiotKVM no recibe imagen de la capturadora".into())
    }
    fn wait(&self, o: &WaitOpts, cancel: &dyn Fn() -> bool) -> Result<bool> {
        wait(&self.tap, o, cancel)
    }
}

/// Capturadora propia (servicio sin ventana): se abre al pedir la primera imagen y se apaga sola al rato.
pub struct OwnScreen {
    tap: Arc<Tap>,
    run: Mutex<Option<(Arc<Latest>, String)>>,
}

impl Default for OwnScreen {
    fn default() -> Self {
        OwnScreen { tap: Tap::new(), run: Mutex::new(None) }
    }
}

/// Fuente para capturas sin ventana: `RIOTKVM_VIDEO`, la elegida en la ventana o la primera capturadora. Nunca una webcam
/// por las buenas.
fn pick_source() -> Result<(Source, String)> {
    let saved = || riotkvm_core::config::load("video_source.txt").and_then(|t| t.lines().next().map(String::from));
    let pref = riotkvm_core::config::env("VIDEO").filter(|v| !v.is_empty()).or_else(|| saved().filter(|s| s != "none")).unwrap_or_else(|| "auto".into());
    if pref == "pattern" {
        return Ok((Source::Pattern, "patrón de prueba".into()));
    }
    if pref == "none" {
        return Err(Error::Usage("vídeo desactivado (RIOTKVM_VIDEO=none)".into()));
    }
    let devs = crate::list_devices();
    let named = devs.iter().find(|d| pref != "auto" && d.name.eq_ignore_ascii_case(&pref));
    match named.or_else(|| devs.iter().find(|d| d.capture_card)) {
        Some(d) => Ok((Source::Native { name: Some(d.name.clone()), index: Some(d.index) }, d.name.clone())),
        None => Err(Error::DeviceNotFound("no hay ninguna capturadora HDMI conectada (elige otra fuente con RIOTKVM_VIDEO=<nombre>)".into())),
    }
}

impl OwnScreen {
    fn start(&self) -> Result<Arc<Latest>> {
        let mut g = self.run.lock().unwrap();
        if let Some((l, _)) = g.as_ref().filter(|(l, _)| !l.stopped()) {
            return Ok(l.clone());
        }
        let (src, desc) = pick_source()?;
        let mut mode = Mode { w: 1920, h: 1080, fps: 30, format: "mjpeg".into() };
        if let Source::Native { index: Some(i), .. } = &src {
            if let Some(m) = crate::pick_mode((mode.w, mode.h, mode.fps), &crate::native::modes(*i)) {
                mode = Mode { w: m.0, h: m.1, fps: m.2, format: mode.format };
            }
        }
        let latest = Latest::new();
        latest.set_tap(self.tap.clone());
        let _ = self.tap.after(Instant::now(), Duration::ZERO); // desde ya: el primer cuadro no se pierde
        let _ = crate::start(&src, &mode, latest.clone());
        let (l, tap) = (latest.clone(), self.tap.clone());
        std::thread::spawn(move || {
            while !l.stopped() {
                std::thread::sleep(Duration::from_secs(1));
                let _ = l.take(); // nadie más los consume
                if tap.idle() {
                    l.stop();
                }
            }
        });
        *g = Some((latest.clone(), desc));
        Ok(latest)
    }
}

impl Screen for OwnScreen {
    fn shot(&self, o: &ShotOpts) -> Result<Shot> {
        let l = self.start()?;
        let mut s = shot(&self.tap, o, || l.error().unwrap_or_else(|| "la capturadora no da imagen".into()))?;
        s.desc = self.run.lock().unwrap().as_ref().map(|r| r.1.clone()).unwrap_or_default();
        Ok(s)
    }
    fn wait(&self, o: &WaitOpts, cancel: &dyn Fn() -> bool) -> Result<bool> {
        self.start()?;
        wait(&self.tap, o, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seq: u64, paint: impl Fn(usize, usize) -> u8) -> Frame {
        let (w, h) = (640usize, 360usize);
        let mut rgba = vec![255u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let v = paint(x, y);
                rgba[(y * w + x) * 4..][..3].fill(v);
            }
        }
        Frame { w: w as u32, h: h as u32, rgba, seq, arrived: Instant::now(), decode: Duration::ZERO }
    }

    #[test]
    fn un_cursor_no_es_un_cambio_y_una_ventana_si() {
        let (a, cur, win) = (
            grid(&frame(1, |_, _| 20)),
            grid(&frame(2, |x, y| if (100..108).contains(&x) && (100..116).contains(&y) { 230 } else { 20 })),
            grid(&frame(3, |x, y| if (100..300).contains(&x) && (100..200).contains(&y) { 230 } else { 20 })),
        );
        assert!(!differs(&a, &cur));
        assert!(differs(&a, &win));
    }

    #[test]
    fn captura_reducida_con_antiguedad() {
        let s = encode(&frame(9, |_, _| 128), &ShotOpts { max_width: 320, ..Default::default() }).unwrap();
        assert_eq!((s.size, s.source, s.seq), ((320, 180), (640, 360), 9));
        assert_eq!(&s.data[..2], &[0xFF, 0xD8]);
        assert!(s.age_ms < 1000);
    }

    /// La captura JPEG con mozjpeg sale como con el codificador de `image` de antes: mismo tamaño de imagen, la misma
    /// calidad (PSNR contra el original) y casi los mismos píxeles, en una pantalla con barras, rejilla y «texto».
    #[test]
    fn jpeg_de_mozjpeg_igual_que_el_de_image() {
        let (w, h) = (1280usize, 720usize);
        let mut rgba = crate::pattern::background(w, h);
        crate::pattern::overlay(&mut rgba, w, h, 12345);
        // «texto»: trazos finos de alto contraste en la mitad de abajo (lo que más sufre en JPEG)
        let mut seed = 0x2545_F491u32;
        for y in (h / 2..h - 40).step_by(14) {
            for x in 40..w - 40 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                if seed >> 29 == 0 {
                    for dy in 0..9 {
                        rgba[((y + dy) * w + x) * 4..][..3].fill(250);
                    }
                }
            }
        }
        let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        let psnr = |jpg: &[u8]| {
            let (out, dw, dh) = crate::native::decode_mjpeg(jpg, false).unwrap();
            assert_eq!((dw as usize, dh as usize), (w, h));
            let se: f64 = out.chunks_exact(4).zip(rgb.chunks_exact(3)).flat_map(|(a, b)| (0..3).map(move |i| (a[i] as f64 - b[i] as f64).powi(2))).sum();
            (10.0 * (255.0f64.powi(2) / (se / (w * h * 3) as f64)).log10(), out)
        };
        for q in [50u8, 75, 90] {
            let new = jpeg(&rgb, w as u32, h as u32, q).unwrap();
            let mut old = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut old, q).encode(&rgb, w as u32, h as u32, image::ExtendedColorType::Rgb8).unwrap();
            let ((pn, dn), (po, dold)) = (psnr(&new), psnr(&old));
            let mad = dn.iter().zip(&dold).map(|(a, b)| (*a as i32 - *b as i32).unsigned_abs() as f64).sum::<f64>() / dn.len() as f64;
            println!("q{q}: mozjpeg {} B {pn:.2} dB · image {} B {po:.2} dB · diferencia media {mad:.3}", new.len(), old.len());
            assert!(pn >= po - 0.25, "q{q}: mozjpeg {pn:.2} dB, image {po:.2} dB");
            assert!(mad < 1.0, "q{q}: los píxeles difieren de media {mad:.3}");
        }
    }

    #[test]
    fn el_tap_da_cuadros_posteriores_y_la_ventana_no_los_pierde() {
        let (l, tap) = (Latest::new(), Tap::new());
        l.set_tap(tap.clone());
        l.publish(frame(1, |_, _| 0));
        assert!(tap.after(Instant::now(), Duration::ZERO).is_none(), "el cuadro viejo no vale");
        let l2 = l.clone();
        let j = std::thread::spawn(move || {
            for i in 2..40 {
                std::thread::sleep(Duration::from_millis(10));
                l2.publish(frame(i, move |_, _| if i < 12 { (i * 20) as u8 } else { 0 }));
            }
        });
        let wo = |change, quiet| WaitOpts { change, timeout: 5.0, quiet };
        assert!(wait(&tap, &wo(true, 0.0), &|| false).unwrap());
        assert!(wait(&tap, &wo(false, 0.1), &|| false).unwrap());
        assert!(l.take().is_some());
        j.join().unwrap();
        assert!(!wait(&tap, &WaitOpts { change: true, timeout: 0.05, quiet: 0.0 }, &|| false).unwrap());
    }
}
