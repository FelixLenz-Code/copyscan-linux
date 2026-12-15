//! CopyScan Linux – Kopieren, Scannen und PDF für Linux (SANE + CUPS).
//!
//! Die Oberfläche (ui/) spricht über Tauri-Befehle mit diesem Backend. Bilder
//! liefert ein eigenes URI-Schema `cs://localhost/page/<id>/<art>?v=<version>`,
//! damit große Scans nicht als JSON durch die IPC müssen.

mod imaging;
mod page;
mod pdf;
mod printing;
mod sane;
mod settings;
mod update;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::http::{Response, StatusCode};
use tauri::{AppHandle, Emitter, Manager, State};

use page::{Edits, Page, PageInfo};
use settings::{Settings, Store};

type Shared<T> = Arc<Mutex<T>>;

struct AppState {
    tmpdir: PathBuf,
    store: Store,
    settings: Mutex<Settings>,
    /// Seitenreihenfolge (IDs)
    order: Mutex<Vec<u64>>,
    pages: Mutex<HashMap<u64, Shared<Page>>>,
    next_id: AtomicU64,
    next_batch: AtomicU64,
    scan: sane::ScanHandle,
    scanning: AtomicBool,
}

impl AppState {
    fn page(&self, id: u64) -> Result<Shared<Page>, String> {
        self.pages
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .ok_or_else(|| "Seite nicht gefunden.".to_string())
    }

    /// Vollbild-Caches aller anderen Seiten freigeben – nur die gerade
    /// bearbeitete Seite hält ihre (großen) Vollbilder im Speicher.
    fn release_others(&self, keep: u64) {
        let others: Vec<Shared<Page>> = self
            .pages
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| **id != keep)
            .map(|(_, p)| p.clone())
            .collect();
        for p in others {
            if let Ok(mut p) = p.try_lock() {
                p.release_full();
            }
        }
    }

    fn ordered(&self, ids: Option<Vec<u64>>) -> Result<Vec<Shared<Page>>, String> {
        let ids = ids.unwrap_or_else(|| self.order.lock().unwrap().clone());
        if ids.is_empty() {
            return Err("Keine Seiten vorhanden.".into());
        }
        ids.into_iter().map(|id| self.page(id)).collect()
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(err)?
}

// ---------------------------------------------------------------------------
//  Einstellungen & Umgebung
// ---------------------------------------------------------------------------

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> Settings {
    state.settings.lock().unwrap().clone()
}

#[tauri::command]
fn save_settings(state: State<'_, AppState>, settings: Settings) -> Result<(), String> {
    state.store.save(&settings).map_err(err)?;
    *state.settings.lock().unwrap() = settings;
    Ok(())
}

/// Hell/Dunkel des Systems. GNOME stellt das über `color-scheme` ein, das
/// WebKitGTK nicht zuverlässig als prefers-color-scheme weiterreicht.
#[tauri::command]
fn system_theme(window: tauri::Window) -> String {
    let gs = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    if gs.contains("prefer-dark") {
        return "dark".into();
    }
    if gs.contains("prefer-light") || gs.contains("default") {
        return "light".into();
    }
    match window.theme() {
        Ok(tauri::Theme::Dark) => "dark".into(),
        _ => "light".into(),
    }
}

/// Sucht Scanner; jedes gefundene Gerät kommt sofort als `device-found`.
#[tauri::command]
async fn list_devices(app: AppHandle) -> Result<Vec<sane::Device>, String> {
    blocking(move || {
        Ok(sane::discover(|d| {
            let _ = app.emit("device-found", d.clone());
        }))
    })
    .await
}

#[tauri::command]
async fn probe_device(device: String) -> Result<sane::Capabilities, String> {
    blocking(move || Ok(sane::probe(&device))).await
}

#[tauri::command]
async fn list_printers() -> Result<printing::Printers, String> {
    blocking(|| Ok(printing::list_printers())).await
}

// ---------------------------------------------------------------------------
//  Scannen
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScanArgs {
    device: String,
    source: Option<String>,
    resolution: u32,
    mode: String,
    format: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanProgress {
    percent: Option<f32>,
    /// ADF: Nummer des gerade eingezogenen Blatts
    sheet: Option<u32>,
    /// Seite liegt vor und wird aufbereitet
    processing: bool,
}

#[tauri::command]
async fn scan(app: AppHandle, args: ScanArgs) -> Result<Vec<PageInfo>, String> {
    let state = app.state::<AppState>();
    if state.scanning.swap(true, Ordering::SeqCst) {
        return Err("Es läuft bereits ein Scan.".into());
    }
    let app2 = app.clone();
    let result = blocking(move || {
        let state = app2.state::<AppState>();
        let (w, h) = settings::format_dims(&args.format);
        let req = sane::ScanRequest {
            device: args.device.clone(),
            source: args.source.clone(),
            resolution: args.resolution,
            mode: args.mode.clone(),
            width_mm: w,
            height_mm: h,
        };
        let batch = state.next_batch.fetch_add(1, Ordering::SeqCst);
        let prefix = state.tmpdir.join(format!("scan_{batch:03}_"));
        let mut new_pages = Vec::new();
        let mut page_err: Option<String> = None;
        let res = sane::scan(&req, &prefix, &state.scan, |ev| match ev {
            sane::ScanEvent::Progress(p) => {
                let _ = app2.emit("scan-progress", ScanProgress { percent: Some(p), sheet: None, processing: false });
            }
            sane::ScanEvent::Feeding(n) => {
                let _ = app2.emit("scan-progress", ScanProgress { percent: None, sheet: Some(n), processing: false });
            }
            sane::ScanEvent::PageDone(path) => {
                let _ = app2.emit("scan-progress", ScanProgress { percent: None, sheet: None, processing: true });
                let id = state.next_id.fetch_add(1, Ordering::SeqCst);
                let mut page = Page::new(id, path, args.format.clone(), args.resolution, &args.mode);
                // gleich fertig aufbereiten, damit Miniatur und Maße bereitstehen
                match page.thumb_jpeg() {
                    Ok(_) => {
                        let info = page.info();
                        state.pages.lock().unwrap().insert(id, Arc::new(Mutex::new(page)));
                        state.order.lock().unwrap().push(id);
                        state.release_others(id);
                        let _ = app2.emit("scan-page", info.clone());
                        new_pages.push(info);
                    }
                    Err(e) => page_err = Some(e.to_string()),
                }
            }
        });
        match (res, page_err) {
            (Ok(_), None) => Ok(new_pages),
            (Ok(_), Some(e)) => Err(e),
            // ADF: Fehler nach mindestens einer Seite (z. B. Stau) – die
            // fertigen Seiten behalten und trotzdem melden.
            (Err(e), _) if !new_pages.is_empty() => {
                let _ = app2.emit("scan-warning", e.to_string());
                Ok(new_pages)
            }
            (Err(e), _) => Err(e.to_string()),
        }
    })
    .await;
    state.scanning.store(false, Ordering::SeqCst);
    result
}

#[tauri::command]
fn cancel_scan(state: State<'_, AppState>) -> bool {
    state.scan.cancel()
}

// ---------------------------------------------------------------------------
//  Seiten
// ---------------------------------------------------------------------------

// Befehle, die Seiten sperren, sind async: Synchrone Befehle liefen im
// Haupt-Thread und würden das Fenster einfrieren, solange eine Seite im
// Hintergrund gerendert wird.

#[tauri::command]
async fn list_pages(state: State<'_, AppState>) -> Result<Vec<PageInfo>, String> {
    let order = state.order.lock().unwrap().clone();
    Ok(order
        .into_iter()
        .filter_map(|id| state.page(id).ok())
        .map(|p| p.lock().unwrap().info())
        .collect())
}

/// Bearbeitung setzen (billig). Die Vorschau holt sich die Oberfläche danach
/// über `cs://…/preview`; das Vollbild rendert erst `commit_page`.
#[tauri::command]
async fn update_page(state: State<'_, AppState>, id: u64, edits: Edits) -> Result<PageInfo, String> {
    let page = state.page(id)?;
    let mut p = page.lock().unwrap();
    p.set_edits(edits);
    Ok(p.info())
}

/// Vollbild + Miniatur für die aktuelle Version rendern.
#[tauri::command]
async fn commit_page(app: AppHandle, id: u64) -> Result<PageInfo, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let page = state.page(id)?;
        let info = {
            let mut p = page.lock().unwrap();
            p.thumb_jpeg().map_err(err)?;
            p.info()
        };
        state.release_others(id);
        Ok(info)
    })
    .await
}

#[tauri::command]
async fn reorder_pages(state: State<'_, AppState>, order: Vec<u64>) -> Result<(), String> {
    let pages = state.pages.lock().unwrap();
    *state.order.lock().unwrap() = order.into_iter().filter(|id| pages.contains_key(id)).collect();
    Ok(())
}

fn remove_page_files(page: &Page) {
    let _ = std::fs::remove_file(&page.original);
}

#[tauri::command]
async fn delete_page(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    state.order.lock().unwrap().retain(|x| *x != id);
    let removed = state.pages.lock().unwrap().remove(&id);
    if let Some(p) = removed {
        remove_page_files(&p.lock().unwrap());
    }
    Ok(())
}

#[tauri::command]
async fn clear_pages(state: State<'_, AppState>) -> Result<(), String> {
    state.order.lock().unwrap().clear();
    let all: Vec<_> = state.pages.lock().unwrap().drain().map(|(_, p)| p).collect();
    for p in all {
        remove_page_files(&p.lock().unwrap());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
//  Ausgabe
// ---------------------------------------------------------------------------

/// Baut das PDF. Haben alle Seiten dasselbe (unbeschnittene) Format, ist die
/// PDF-Seite exakt dieses Format; sonst gilt die natürliche Größe je Seite.
/// Gibt das gemeinsame CUPS-Medium zurück, falls es eines gibt.
fn build_pdf(state: &AppState, pages: &[Shared<Page>], target: &std::path::Path) -> Result<Option<&'static str>, String> {
    let formats: Vec<Option<String>> = pages
        .iter()
        .map(|p| p.lock().unwrap().output_format().map(str::to_string))
        .collect();
    let common = match formats.first() {
        Some(Some(f)) if formats.iter().all(|x| x.as_deref() == Some(f.as_str())) => Some(f.clone()),
        _ => None,
    };
    let paper = common.as_deref().map(settings::paper_for);
    let current = state.order.lock().unwrap().last().copied();
    let file = std::fs::File::create(target).map_err(|e| format!("Datei nicht schreibbar: {e}"))?;
    let out = std::io::BufWriter::new(file);
    pdf::write_pdf(
        pages.len(),
        |i| {
            let mut p = pages[i].lock().unwrap();
            let image = p.render_full()?;
            let page = pdf::PdfPage { image, color: p.edits.color, dpi: p.dpi, paper_mm: paper };
            if Some(p.id) != current {
                p.release_full();
            }
            Ok(page)
        },
        out,
    )
    .map_err(err)?;
    Ok(common.as_deref().map(settings::cups_media))
}

#[tauri::command]
async fn save_pdf(app: AppHandle, path: String, ids: Option<Vec<u64>>) -> Result<String, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let mut path = PathBuf::from(path);
        if path.extension().map(|e| !e.eq_ignore_ascii_case("pdf")).unwrap_or(true) {
            path.set_extension("pdf");
        }
        let pages = state.ordered(ids)?;
        build_pdf(&state, &pages, &path)?;
        if let Some(dir) = path.parent() {
            let mut s = state.settings.lock().unwrap();
            s.last_dir = Some(dir.to_string_lossy().into());
            let _ = state.store.save(&s);
        }
        Ok(path.to_string_lossy().into())
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrintArgs {
    printer: String,
    copies: u32,
    quality: u8,
    ids: Option<Vec<u64>>,
}

#[tauri::command]
async fn print(app: AppHandle, args: PrintArgs) -> Result<(), String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let pages = state.ordered(args.ids)?;
        let n = state.next_batch.fetch_add(1, Ordering::SeqCst);
        let pdf_path = state.tmpdir.join(format!("druck_{n:03}.pdf"));
        let media = build_pdf(&state, &pages, &pdf_path)?;
        let job = printing::PrintJob { printer: &args.printer, copies: args.copies, media, quality: args.quality };
        let res = printing::print_pdf(&pdf_path, &job).map_err(err);
        // CUPS hat die Datei beim Einreihen kopiert
        let _ = std::fs::remove_file(&pdf_path);
        res
    })
    .await
}

// ---------------------------------------------------------------------------
//  Bild-Protokoll
// ---------------------------------------------------------------------------

fn serve_image(app: &AppHandle, path: &str) -> Result<Vec<u8>, String> {
    // /page/<id>/<art>
    let mut parts = path.trim_start_matches('/').split('/');
    let (Some("page"), Some(id), Some(kind)) = (parts.next(), parts.next(), parts.next()) else {
        return Err("unbekannter Pfad".into());
    };
    let id: u64 = id.parse().map_err(err)?;
    let state = app.state::<AppState>();
    let page = state.page(id)?;
    let data = {
        let mut p = page.lock().unwrap();
        match kind {
            "thumb" => p.thumb_jpeg(),
            "full" => p.full_jpeg(),
            "preview" => p.preview_jpeg(page::Preview::Final),
            "uncropped" => p.preview_jpeg(page::Preview::Uncropped),
            "plain" => p.preview_jpeg(page::Preview::Plain),
            _ => return Err("unbekannte Bildart".into()),
        }
        .map_err(err)?
    };
    if kind == "full" {
        state.release_others(id);
    }
    Ok(data)
}

// ---------------------------------------------------------------------------
//  Start
// ---------------------------------------------------------------------------

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let tmpdir = std::env::temp_dir().join(format!("copyscan_linux_{}", std::process::id()));
    std::fs::create_dir_all(&tmpdir).expect("Temp-Ordner anlegen");
    let tmp_cleanup = tmpdir.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            let dir = app.path().app_config_dir()?;
            let store = Store::new(dir);
            let settings = store.load();
            app.manage(AppState {
                tmpdir: tmpdir.clone(),
                store,
                settings: Mutex::new(settings),
                order: Mutex::new(Vec::new()),
                pages: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(1),
                next_batch: AtomicU64::new(1),
                scan: sane::ScanHandle::default(),
                scanning: AtomicBool::new(false),
            });
            #[cfg(debug_assertions)]
            update::selftest(app.handle());
            Ok(())
        })
        .register_asynchronous_uri_scheme_protocol("cs", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let path = request.uri().path().to_string();
            std::thread::spawn(move || {
                let resp = match serve_image(&app, &path) {
                    Ok(data) => Response::builder()
                        .header("Content-Type", "image/jpeg")
                        // URLs tragen die Version (?v=), also gefahrlos cachebar
                        .header("Cache-Control", "max-age=31536000, immutable")
                        .header("Access-Control-Allow-Origin", "*")
                        .body(data),
                    Err(e) => Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .header("Content-Type", "text/plain")
                        .body(e.into_bytes()),
                };
                responder.respond(resp.unwrap());
            });
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            system_theme,
            list_devices,
            probe_device,
            list_printers,
            scan,
            cancel_scan,
            list_pages,
            update_page,
            commit_page,
            reorder_pages,
            delete_page,
            clear_pages,
            save_pdf,
            print,
            update::app_version,
            update::check_update,
            update::install_update,
            update::open_releases,
        ])
        .build(tauri::generate_context!())
        .expect("Tauri-Anwendung konnte nicht starten")
        .run(move |_app, event| {
            if let tauri::RunEvent::Exit = event {
                let _ = std::fs::remove_dir_all(&tmp_cleanup);
            }
        });
}

/// Ende-zu-Ende mit echtem Scanner:
/// `COPYSCAN_DEVICE=pixma:04A91901 cargo test --release hardware -- --ignored --nocapture`
#[cfg(test)]
mod hardware {
    use super::*;

    #[test]
    #[ignore]
    fn hardware() {
        let Ok(device) = std::env::var("COPYSCAN_DEVICE") else { return };
        let dir = std::env::temp_dir().join(format!("copyscan_hw_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let caps = sane::probe(&device);
        println!("Fähigkeiten: {caps:?}");
        let req = sane::ScanRequest {
            device,
            source: caps.sources.first().map(|s| s.id.clone()),
            resolution: 300,
            mode: "Color".into(),
            width_mm: 210.0,
            height_mm: 297.0,
        };
        let t = std::time::Instant::now();
        let mut steps = 0;
        let mut paths = Vec::new();
        let n = sane::scan(&req, &dir.join("scan_001_"), &sane::ScanHandle::default(), |ev| match ev {
            sane::ScanEvent::Progress(_) => steps += 1,
            sane::ScanEvent::PageDone(p) => paths.push(p),
            sane::ScanEvent::Feeding(_) => {}
        })
        .expect("Scan");
        println!("{n} Seite(n) in {:?}, {steps} Fortschrittsmeldungen", t.elapsed());
        assert_eq!(n, 1);
        assert!(steps > 5, "Fortschritt kam nicht an");

        let mut page = Page::new(1, paths[0].clone(), "a4".into(), 300, "Color");
        let t = std::time::Instant::now();
        let thumb = page.thumb_jpeg().unwrap();
        println!("Aufbereiten + Miniatur: {:?} ({} KB)", t.elapsed(), thumb.len() / 1024);
        let mut e = page.edits.clone();
        e.brightness = 1.1;
        page.set_edits(e);
        let t = std::time::Instant::now();
        let prev = page.preview_jpeg(page::Preview::Final).unwrap();
        println!("Vorschau nach Regler: {:?} ({} KB)", t.elapsed(), prev.len() / 1024);
        let mut e = page.edits.clone();
        e.contrast = 1.2;
        page.set_edits(e);
        let t = std::time::Instant::now();
        page.preview_jpeg(page::Preview::Final).unwrap();
        println!("zweite Reglerbewegung: {:?}", t.elapsed());
        let info = page.info();
        println!("Maße {}x{} (Miniatur {}/{})", info.width, info.height, info.thumb_version, info.version);
        let full = page.render_full().unwrap();
        assert_eq!(full.dimensions(), (info.width, info.height), "berechnete Maße falsch");

        let pdf_path = dir.join("test.pdf");
        let img = page.render_full().unwrap();
        let file = std::fs::File::create(&pdf_path).unwrap();
        pdf::write_pdf(
            1,
            |_| Ok(pdf::PdfPage { image: img.clone(), color: imaging::ColorMode::Color, dpi: 300, paper_mm: Some((210.0, 297.0)) }),
            file,
        )
        .unwrap();
        let size = std::fs::metadata(&pdf_path).unwrap().len();
        println!("PDF: {} KB -> {}", size / 1024, pdf_path.display());
    }
}
