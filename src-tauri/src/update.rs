//! Updates von GitHub: `latest.json` des neuesten Releases, signiert mit dem
//! Schlüssel aus dem Release-Workflow. Installiert wird nur, was zur
//! eingebauten Signatur passt (Tauri-Updater, minisign).
//!
//! Ersetzen kann sich nur das AppImage selbst. Eine .deb-Installation gehört
//! der Paketverwaltung – dort zeigt die App das Update nur an und öffnet die
//! Release-Seite.

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::UpdaterExt;

const RELEASES: &str = "https://github.com/FelixLenz-Code/copyscan-linux/releases/latest";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub current: String,
    pub notes: Option<String>,
    /// läuft als AppImage und kann sich selbst ersetzen
    pub can_install: bool,
}

#[derive(Clone, Serialize)]
struct Progress {
    received: u64,
    total: Option<u64>,
}

fn is_appimage() -> bool {
    std::env::var_os("APPIMAGE").is_some()
}

fn err(e: impl std::fmt::Display) -> String {
    format!("Update-Prüfung fehlgeschlagen: {e}")
}

#[tauri::command]
pub fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
    let update = app.updater().map_err(err)?.check().await.map_err(err)?;
    Ok(update.map(|u| UpdateInfo {
        version: u.version.clone(),
        current: u.current_version.clone(),
        notes: u.body.clone(),
        can_install: is_appimage(),
    }))
}

/// Lädt das Update, prüft die Signatur, ersetzt das AppImage und startet neu.
#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    if !is_appimage() {
        return Err("Diese Installation wird über die Paketverwaltung aktualisiert.".into());
    }
    let update = app
        .updater()
        .map_err(err)?
        .check()
        .await
        .map_err(err)?
        .ok_or_else(|| "Es ist kein Update verfügbar.".to_string())?;
    let mut received = 0u64;
    let app2 = app.clone();
    update
        .download_and_install(
            move |chunk, total| {
                received += chunk as u64;
                let _ = app2.emit("update-progress", Progress { received, total });
            },
            || {},
        )
        .await
        .map_err(|e| format!("Update fehlgeschlagen: {e}"))?;
    app.restart();
}

#[tauri::command]
pub fn open_releases(app: AppHandle) -> Result<(), String> {
    app.opener().open_url(RELEASES, None::<&str>).map_err(|e| e.to_string())
}

/// Nur im Debug-Build: kompletter Update-Durchlauf ohne Oberfläche (prüfen,
/// laden, Signatur kontrollieren, AppImage ersetzen), dann Ende statt Neustart.
/// `COPYSCAN_UPDATE_SELFTEST=1 APPIMAGE=… ./copyscan-linux`
#[cfg(debug_assertions)]
pub fn selftest(app: &AppHandle) {
    if std::env::var_os("COPYSCAN_UPDATE_SELFTEST").is_none() {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result: Result<String, String> = async {
            let update = app.updater().map_err(err)?.check().await.map_err(err)?;
            let Some(update) = update else { return Ok("kein Update".into()) };
            eprintln!("SELFTEST gefunden: {} -> {}", update.current_version, update.version);
            update
                .download_and_install(|_, _| {}, || {})
                .await
                .map_err(|e| format!("Installation: {e}"))?;
            Ok("installiert".into())
        }
        .await;
        eprintln!("SELFTEST {result:?}");
        app.exit(0);
    });
}
