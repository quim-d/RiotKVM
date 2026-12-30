//! Lectura del portapapeles del sistema local (solo texto). El contenido nunca se registra.

#[cfg(windows)]
pub fn read_text() -> Result<String, String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    const CF_BITMAP: u32 = 2;
    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;
    unsafe {
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            return Err(crate::i18n::t("cb.open").into());
        }
        let r = (|| {
            if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
                return Err(if IsClipboardFormatAvailable(CF_HDROP) != 0 {
                    crate::i18n::t("cb.files").to_string()
                } else if IsClipboardFormatAvailable(CF_BITMAP) != 0 || IsClipboardFormatAvailable(CF_DIB) != 0 {
                    crate::i18n::t("cb.image").to_string()
                } else {
                    crate::i18n::t("cb.no_text").to_string()
                });
            }
            let h = GetClipboardData(CF_UNICODETEXT);
            if h.is_null() {
                return Err(crate::i18n::t("cb.read").to_string());
            }
            let p = GlobalLock(h) as *const u16;
            if p.is_null() {
                return Err(crate::i18n::t("cb.lock").to_string());
            }
            let mut len = 0usize;
            while *p.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
            GlobalUnlock(h);
            Ok(s)
        })();
        CloseClipboard();
        r
    }
}

#[cfg(not(windows))]
pub fn read_text() -> Result<String, String> {
    Err(crate::i18n::t("cb.windows_only").into())
}

/// Imagen del portapapeles guardada como PNG en un temporal (para pegarla en el terminal como ruta). `None` si no hay.
#[cfg(target_os = "macos")]
pub fn save_image() -> Option<std::path::PathBuf> {
    let dir = std::env::temp_dir().join("riotkvm-paste");
    std::fs::create_dir_all(&dir).ok()?;
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    let path = dir.join(format!("imagen-{ts}.png"));
    let p = path.to_str()?.replace('"', "");
    // PNG directo (capturas) o, si solo hay TIFF (copiar desde Vista Previa/navegador), convertido por el sistema
    let script = format!(
        "try\nset d to (the clipboard as «class PNGf»)\non error\nreturn \"no\"\nend try\nset f to open for access POSIX file \"{p}\" with write permission\nset eof f to 0\nwrite d to f\nclose access f\nreturn \"ok\""
    );
    let out = std::process::Command::new("osascript").arg("-e").arg(script).output().ok()?;
    (String::from_utf8_lossy(&out.stdout).trim() == "ok" && path.metadata().map(|m| m.len() > 0).unwrap_or(false)).then_some(path)
}

#[cfg(not(target_os = "macos"))]
pub fn save_image() -> Option<std::path::PathBuf> {
    None
}
