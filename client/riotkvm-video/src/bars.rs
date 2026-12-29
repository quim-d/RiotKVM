//! Franjas negras del vídeo. Si el servidor tiene una pantalla de otra proporción (un Mac 16:10 duplicado por HDMI a 16:9),
//! la imagen llega con franjas negras a los lados o arriba y abajo. El ratón absoluto recorre solo la pantalla real, así
//! que las coordenadas deben repartirse sobre la zona con imagen y no sobre el cuadro entero.

/// Zona con imagen en píxeles del cuadro: `[x0, y0, x1, y1)`.
pub type Area = [u32; 4];

/// Brillo máximo (0..255) que aún cuenta como negro: el MJPEG de las capturadoras deja algo de ruido en el negro.
const BLACK: u16 = 24;
/// Muestras por columna o fila.
const SAMPLES: u32 = 48;

/// Zona con imagen de un cuadro RGBA. Solo quita franjas simétricas (las de un cambio de proporción); si no las hay, o el
/// cuadro está entero en negro, devuelve el cuadro entero.
pub fn active_area(w: u32, h: u32, rgba: &[u8]) -> Area {
    let full = [0, 0, w, h];
    if w < 16 || h < 16 || rgba.len() < (w * h * 4) as usize {
        return full;
    }
    let dark = |x: u32, y: u32| {
        let i = ((y * w + x) * 4) as usize;
        rgba[i].max(rgba[i + 1]).max(rgba[i + 2]) as u16 <= BLACK
    };
    let col_dark = |x: u32| (0..SAMPLES).all(|k| dark(x, (k * 2 + 1) * h / (SAMPLES * 2)));
    let row_dark = |y: u32| (0..SAMPLES).all(|k| dark((k * 2 + 1) * w / (SAMPLES * 2), y));
    let left = (0..w / 3).find(|&x| !col_dark(x));
    let Some(left) = left else { return full }; // negro entero (o franjas de más de un tercio): no se toca
    let right = (0..w / 3).find(|&x| !col_dark(w - 1 - x)).unwrap_or(0);
    let top = (0..h / 3).find(|&y| !row_dark(y)).unwrap_or(0);
    let bottom = (0..h / 3).find(|&y| !row_dark(h - 1 - y)).unwrap_or(0);
    let (x0, x1) = symmetric(left, right, w);
    let (y0, y1) = symmetric(top, bottom, h);
    [x0, y0, x1, y1]
}

/// ¿Cuadro entero en negro? Llega señal pero no hay imagen: BIOS que la capturadora no muestra (#6), pantalla apagada o en
/// reposo. Muestrea una rejilla de `SAMPLES`×`SAMPLES` puntos: barato para hacerlo cada medio segundo.
pub fn is_black(w: u32, h: u32, rgba: &[u8]) -> bool {
    if w == 0 || h == 0 || rgba.len() < (w as usize * h as usize * 4) {
        return false;
    }
    (0..SAMPLES).all(|j| {
        let y = (j * 2 + 1) * h / (SAMPLES * 2);
        (0..SAMPLES).all(|k| {
            let i = ((y * w + (k * 2 + 1) * w / (SAMPLES * 2)) * 4) as usize;
            rgba[i].max(rgba[i + 1]).max(rgba[i + 2]) as u16 <= BLACK
        })
    })
}

/// Las dos franjas de un eje, si parecen de cambio de proporción: parecidas y de al menos el 1 % del lado.
fn symmetric(a: u32, b: u32, len: u32) -> (u32, u32) {
    let min = (len / 100).max(2);
    let tol = (len / 100).max(4);
    if a >= min && b >= min && a.abs_diff(b) <= tol {
        (a, len - b)
    } else {
        (0, len)
    }
}

/// Coordenadas del cuadro (`px`, `py`) pasadas a la zona con imagen: devuelve la posición dentro de ella y su tamaño.
pub fn to_area(px: f64, py: f64, a: Area) -> (f64, f64, u32, u32) {
    let (aw, ah) = (a[2].saturating_sub(a[0]).max(2), a[3].saturating_sub(a[1]).max(2));
    (px - a[0] as f64, py - a[1] as f64, aw, ah)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negro_entero_y_casi_negro() {
        let (w, h) = (320, 180);
        assert!(is_black(w, h, &vec![8u8; (w * h * 4) as usize]), "ruido del MJPEG sigue siendo negro");
        let mut v = vec![0u8; (w * h * 4) as usize];
        // un texto pequeño en el centro ya no es negro
        for x in 150..170 {
            for y in 85..95 {
                let i = ((y * w + x) * 4) as usize;
                v[i] = 200;
            }
        }
        assert!(!is_black(w, h, &v));
        assert!(!is_black(w, h, &[]), "sin datos no se afirma nada");
    }

    fn frame(w: u32, h: u32, area: Area, val: u8) -> Vec<u8> {
        let mut v = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let inside = x >= area[0] && x < area[2] && y >= area[1] && y < area[3];
                let c = if inside { val } else { 6 }; // negro con ruido
                v[i..i + 4].copy_from_slice(&[c, c, c, 255]);
            }
        }
        v
    }

    #[test]
    fn franjas_de_un_16_10_en_16_9() {
        let f = frame(1280, 720, [64, 0, 1216, 720], 120);
        assert_eq!(active_area(1280, 720, &f), [64, 0, 1216, 720]);
    }

    #[test]
    fn franjas_arriba_y_abajo() {
        let f = frame(640, 480, [0, 60, 640, 420], 200);
        assert_eq!(active_area(640, 480, &f), [0, 60, 640, 420]);
    }

    #[test]
    fn sin_franjas_o_asimetricas_o_todo_negro_no_se_toca() {
        let f = frame(640, 360, [0, 0, 640, 360], 90);
        assert_eq!(active_area(640, 360, &f), [0, 0, 640, 360]);
        // una ventana oscura pegada a un lado no es una franja
        let f = frame(640, 360, [40, 0, 640, 360], 90);
        assert_eq!(active_area(640, 360, &f), [0, 0, 640, 360]);
        let f = frame(640, 360, [0, 0, 0, 0], 0);
        assert_eq!(active_area(640, 360, &f), [0, 0, 640, 360]);
    }

    #[test]
    fn coordenadas_dentro_de_la_zona() {
        let (x, y, w, h) = to_area(64.0, 10.0, [64, 0, 1216, 720]);
        assert_eq!((x, y, w, h), (0.0, 10.0, 1152, 720));
    }

    /// Con una captura real: `RIOTKVM_FRAME=captura.png cargo test -p riotkvm-video -- --ignored franjas_reales`
    #[test]
    #[ignore]
    fn franjas_reales() {
        let p = std::env::var("RIOTKVM_FRAME").expect("RIOTKVM_FRAME");
        let img = image::open(p).unwrap().to_rgba8();
        let (w, h) = img.dimensions();
        println!("zona: {:?} de {w}x{h}", active_area(w, h, img.as_raw()));
    }
}
