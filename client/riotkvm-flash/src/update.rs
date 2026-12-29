//! Actualizaciones: ¿hay un cliente más nuevo en la última release de GitHub? ¿y un firmware más nuevo para el dongle?
//!
//! Una sola consulta a la API (`releases/latest`) sirve para las dos cosas. En macOS, si la app corre desde un
//! `RiotKVM.app`, [`install_macos`] descarga el `.dmg` de su arquitectura, comprueba su SHA-256 (de `SHA256SUMS.txt`
//! o del `digest` de GitHub; sin suma no se instala), copia la app nueva junto a la actual y las intercambia. En Linux
//! y Windows se ofrece la página de la release (los paquetes los instala el sistema).

use crate::release::{self, Availability, GhAsset, GhRelease};
use crate::{http, Cancel, Error, Reporter, Result};
use riotkvm_core::FwVersion;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Tope del `.dmg` (hoy pesa unos 20 MB).
pub const MAX_APP_BYTES: u64 = 400 << 20;

/// Cliente publicado más nuevo que este.
#[derive(Debug, Clone)]
pub struct ClientOffer {
    pub version: FwVersion,
    pub tag: String,
    pub page: String,
    /// El paquete de esta plataforma, si la release lo trae.
    pub asset: Option<GhAsset>,
    /// SHA-256 del paquete (de `SHA256SUMS.txt` o del `digest` de GitHub).
    pub sha256: Option<String>,
}

/// Lo que dice la última release.
#[derive(Debug, Clone)]
pub struct Latest {
    pub tag: String,
    /// Versión del cliente publicada (de la etiqueta `vX.Y.Z`).
    pub client: Option<FwVersion>,
    /// `Some` solo si es más nueva que la que corre.
    pub offer: Option<ClientOffer>,
    pub firmware: Availability,
}

fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86_64"
    }
}

/// Nombre del paquete de esta plataforma para la versión `v` (también con el nombre antiguo del proyecto).
pub fn asset_names(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    for p in ["riotkvm", "quim-dkvm"] {
        if cfg!(target_os = "macos") {
            out.push(format!("{p}-{v}-macos-{}.dmg", arch()));
        } else if cfg!(windows) {
            out.push(format!("{p}-{v}-windows-x86_64.zip"));
        } else {
            out.push(format!("{p}_{v}_amd64.deb"));
            out.push(format!("{p}-{v}-linux-x86_64.tar.gz"));
        }
    }
    out
}

/// Decide a partir de una release ya leída (sin red, salvo `fetch` para `SHA256SUMS.txt` y el manifest).
pub fn evaluate(rel: &GhRelease, current: FwVersion, fetch: &dyn Fn(&str) -> Result<String>) -> Latest {
    let client: Option<FwVersion> = rel.tag_name.parse().ok();
    let firmware = release::resolve(rel, fetch).unwrap_or_else(|e| Availability::None { tag: rel.tag_name.clone(), reason: e.to_string() });
    let offer = client.filter(|v| *v > current).map(|v| {
        let names = asset_names(&v.to_string());
        let asset = names.iter().find_map(|n| rel.assets.iter().find(|a| &a.name == n)).cloned();
        let sha256 = asset.as_ref().and_then(|a| {
            let from_sums = rel.assets.iter().find(|s| s.name == "SHA256SUMS.txt").and_then(|s| fetch(&s.browser_download_url).ok()).and_then(|txt| {
                release::parse_sha256sums(&txt).into_iter().find(|(n, _)| n == &a.name).map(|(_, h)| h)
            });
            from_sums.or_else(|| a.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).map(|h| h.to_ascii_lowercase()))
        });
        ClientOffer { version: v, tag: rel.tag_name.clone(), page: rel.html_url.clone(), asset, sha256 }
    });
    Latest { tag: rel.tag_name.clone(), client, offer, firmware }
}

/// Release simulada para pruebas y capturas (`RIOTKVM_UPDATE_SIM=X.Y.Z`: cliente y firmware X.Y.Z, sin red).
fn simulated(v: &str, current: FwVersion) -> Result<Latest> {
    let version: FwVersion = v.parse().map_err(Error::msg)?;
    let tag = format!("v{version}");
    let firmware = Availability::Offer(release::FirmwareOffer {
        tag: tag.clone(),
        version,
        proto: Some(1),
        asset: format!("riotkvm-fw-{version}.factory.bin"),
        url: String::new(),
        size: None,
        sha256: "0".repeat(64),
        sha_source: release::ShaSource::Manifest,
    });
    let offer = (version > current).then(|| ClientOffer { version, tag: tag.clone(), page: format!("https://github.com/{}/releases/tag/{tag}", release::REPO), asset: None, sha256: None });
    Ok(Latest { tag, client: Some(version), offer, firmware })
}

/// Consulta la última release (sin token: el repo es público).
pub fn check(current: FwVersion) -> Result<Latest> {
    if let Some(v) = riotkvm_core::config::env("UPDATE_SIM") {
        return simulated(&v, current);
    }
    let txt = http::get_text(release::LATEST_API)?;
    let rel: GhRelease = serde_json::from_str(&txt).map_err(|e| Error::msg(format!("respuesta de GitHub ilegible: {e}")))?;
    Ok(evaluate(&rel, current, &|u| http::get_text(u)))
}

/// La versión de este cliente.
pub fn current() -> FwVersion {
    env!("CARGO_PKG_VERSION").parse().unwrap_or(FwVersion::new(0, 0, 0))
}

/// `RiotKVM.app` desde el que corre este ejecutable (macOS), si es el caso.
pub fn running_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let app = exe.parent()?.parent()?.parent()?;
    (app.extension().and_then(|e| e.to_str()) == Some("app") && exe.parent()?.ends_with("Contents/MacOS")).then(|| app.to_path_buf())
}

/// ¿Puede actualizarse sola esta instalación? (macOS, desde un .app, con paquete y suma publicados)
pub fn can_self_update(o: &ClientOffer) -> bool {
    cfg!(target_os = "macos") && running_bundle().is_some() && o.asset.is_some() && o.sha256.is_some()
}

fn run(cmd: &mut Command, what: &str) -> Result<String> {
    let out = cmd.output().map_err(|e| Error::msg(format!("{what}: {e}")))?;
    if !out.status.success() {
        return Err(Error::msg(format!("{what}: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Descarga, verifica e instala la app nueva en lugar de `bundle`. La app vieja queda en `<bundle>.old` hasta el final
/// (si algo falla a mitad, se vuelve a poner). No relanza: eso lo hace quien llama.
pub fn install_macos(o: &ClientOffer, bundle: &Path, rep: &dyn Reporter, cancel: &Cancel) -> Result<()> {
    let asset = o.asset.as_ref().ok_or_else(|| Error::msg("la release no trae el .dmg de esta plataforma"))?;
    let sha = o.sha256.as_deref().ok_or_else(|| Error::msg(format!("{} no tiene suma SHA-256 publicada: no se instala sin verificar", asset.name)))?;
    let data = http::get_bytes(&asset.browser_download_url, MAX_APP_BYTES, &format!("descargando {}", asset.name), rep, cancel)?;
    let got = crate::sha256_hex(&data);
    if got != sha {
        return Err(Error::msg(format!("{}: SHA-256 no coincide (esperado {sha}, obtenido {got})", asset.name)));
    }
    rep.log(&format!("{} descargado y verificado ({} bytes)", asset.name, data.len()));
    cancel.check()?;
    let work = crate::state_dir()?.join("update");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| Error::msg(format!("{}: {e}", work.display())))?;
    let dmg = work.join(&asset.name);
    std::fs::write(&dmg, &data).map_err(|e| Error::msg(format!("{}: {e}", dmg.display())))?;
    let mnt = work.join("mnt");
    std::fs::create_dir_all(&mnt).map_err(|e| Error::msg(e.to_string()))?;
    run(Command::new("hdiutil").arg("attach").args(["-nobrowse", "-readonly", "-noautoopen", "-mountpoint"]).arg(&mnt).arg(&dmg), "montar el .dmg")?;
    let staged = bundle.with_extension("app.new");
    let copy = (|| -> Result<()> {
        let src = std::fs::read_dir(&mnt)
            .map_err(|e| Error::msg(e.to_string()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| p.extension().and_then(|e| e.to_str()) == Some("app"))
            .ok_or_else(|| Error::msg("el .dmg no trae ninguna .app"))?;
        let _ = std::fs::remove_dir_all(&staged);
        run(Command::new("ditto").arg(&src).arg(&staged), "copiar la app nueva")?;
        Ok(())
    })();
    let _ = run(Command::new("hdiutil").arg("detach").arg(&mnt).arg("-force"), "desmontar el .dmg");
    copy?;
    // sin la marca de cuarentena (la descarga no pasa por el navegador, pero ditto podría arrastrarla)
    let _ = Command::new("xattr").args(["-dr", "com.apple.quarantine"]).arg(&staged).status();
    let old = bundle.with_extension("app.old");
    let _ = std::fs::remove_dir_all(&old);
    std::fs::rename(bundle, &old).map_err(|e| Error::msg(format!("no se puede apartar {} (¿permisos?): {e}", bundle.display())))?;
    if let Err(e) = std::fs::rename(&staged, bundle) {
        let _ = std::fs::rename(&old, bundle);
        return Err(Error::msg(format!("no se pudo poner la app nueva: {e}")));
    }
    let _ = std::fs::remove_dir_all(&old);
    let _ = std::fs::remove_dir_all(&work);
    rep.log(&format!("RiotKVM {} instalado en {}", o.version, bundle.display()));
    Ok(())
}

/// Vuelve a abrir la app (instancia nueva) un momento después de que esta se cierre.
pub fn relaunch(bundle: &Path) {
    let _ = Command::new("sh").arg("-c").arg(format!("sleep 1; open -n '{}'", bundle.display().to_string().replace('\'', "'\\''"))).spawn();
}

/// Abre una URL en el navegador.
pub fn open_url(url: &str) {
    let _ = if cfg!(target_os = "macos") {
        Command::new("open").arg(url).spawn()
    } else if cfg!(windows) {
        Command::new("cmd").args(["/C", "start", "", url]).spawn()
    } else {
        Command::new("xdg-open").arg(url).spawn()
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> GhAsset {
        GhAsset { name: name.into(), size: 10, browser_download_url: format!("https://x/{name}"), digest: None }
    }

    #[test]
    fn ofrece_solo_si_es_mas_nueva_y_con_su_suma() {
        let names = asset_names("0.5.0");
        let pkg = names[0].clone();
        let rel = GhRelease { tag_name: "v0.5.0".into(), html_url: "https://github.com/x/releases/tag/v0.5.0".into(), assets: vec![asset(&pkg), asset("SHA256SUMS.txt")] };
        let sums = format!("{}  {pkg}\n", "a".repeat(64));
        let fetch = |u: &str| if u.ends_with("SHA256SUMS.txt") { Ok(sums.clone()) } else { Err(Error::msg("404")) };
        let l = evaluate(&rel, FwVersion::new(0, 4, 0), &fetch);
        let o = l.offer.expect("0.5.0 > 0.4.0");
        assert_eq!(o.version, FwVersion::new(0, 5, 0));
        assert_eq!(o.asset.unwrap().name, pkg);
        assert_eq!(o.sha256.as_deref(), Some("a".repeat(64).as_str()));
        assert!(evaluate(&rel, FwVersion::new(0, 5, 0), &fetch).offer.is_none(), "la misma no se ofrece");
        assert!(evaluate(&rel, FwVersion::new(0, 6, 0), &fetch).offer.is_none(), "una más vieja tampoco");
        let viejo = GhRelease { tag_name: "v0.2.1".into(), html_url: String::new(), assets: vec![] };
        let l = evaluate(&viejo, FwVersion::new(0, 4, 0), &fetch);
        assert!(l.offer.is_none());
        assert!(matches!(l.firmware, Availability::None { .. }), "release sin firmware: se dice, sin error");
    }

    #[test]
    fn sin_suma_no_se_instala_sola() {
        let names = asset_names("0.5.0");
        let rel = GhRelease { tag_name: "v0.5.0".into(), html_url: String::new(), assets: vec![asset(&names[0])] };
        let o = evaluate(&rel, FwVersion::new(0, 4, 0), &|_| Err(Error::msg("404"))).offer.unwrap();
        assert!(o.sha256.is_none());
        assert!(!can_self_update(&o));
    }
}
