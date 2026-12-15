//! CopyScan Linux – Kopieren, Scannen und PDF für Linux (SANE + CUPS).
//!
//! Die Oberfläche (ui/) spricht über Tauri-Befehle mit diesem Backend. Bilder
//! liefert ein eigenes URI-Schema `cs://localhost/page/<id>/<art>?v=<version>`,
//! damit große Scans nicht als JSON durch die IPC müssen.

mod analyze;
mod daemon;
mod imaging;
mod ocr;
mod page;
mod pdf;
mod printing;
mod sane;
mod settings;
mod update;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::http::{Response, StatusCode};
use tauri::{AppHandle, Emitter, Manager, State};

use imaging::ColorMode;
use page::{Edits, Page, PageInfo};
use rayon::prelude::*;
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
    /// Tastenerkennung je Gerät
    buttons: Mutex<HashMap<String, sane::ButtonTracker>>,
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

#[tauri::command]
async fn printer_duplex(printer: String) -> Result<bool, String> {
    blocking(move || Ok(printing::supports_duplex(&printer))).await
}

/// Was Tesseract hier kann (Texterkennung, Ausrichtung).
#[tauri::command]
async fn features() -> Result<ocr::Features, String> {
    blocking(|| Ok(ocr::features())).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ButtonPoll {
    /// Rohwerte (für die Anzeige beim Einrichten)
    values: Option<sane::ButtonValues>,
    /// neu gedrückte Taste
    pressed: Option<String>,
}

/// Tasten am Scanner abfragen; nie während eines Scans.
#[tauri::command]
async fn poll_buttons(app: AppHandle, device: String) -> Result<ButtonPoll, String> {
    if app.state::<AppState>().scanning.load(Ordering::SeqCst) {
        return Ok(ButtonPoll { values: None, pressed: None });
    }
    blocking(move || {
        let state = app.state::<AppState>();
        let values = sane::read_buttons(&device);
        // Belegung mit Tastennummern: Meldungen ohne Nummer sind keine Tasten
        let numbered = state.settings.lock().unwrap().scanner_buttons.get(&device)
            .map(|m| m.keys().any(|k| k.contains("-t")))
            .unwrap_or(false);
        let mut trackers = state.buttons.lock().unwrap();
        let tracker = trackers.entry(device).or_default();
        tracker.set_numbered(numbered);
        let pressed = match &values {
            Some(v) => tracker.update(v.clone()),
            None => {
                tracker.reset();
                None
            }
        };
        Ok(ButtonPoll { values, pressed })
    })
    .await
}

/// Nach einem Scan sind die Tastenwerte womöglich veraltet: neu einpendeln.
fn reset_buttons(state: &AppState) {
    state.buttons.lock().unwrap().values_mut().for_each(|t| t.reset());
}

/// Tasten-Wächter (App per Scannertaste öffnen) ein- oder ausschalten.
#[tauri::command]
async fn set_button_daemon(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    {
        let mut s = state.settings.lock().unwrap();
        s.button_daemon = enabled;
        state.store.save(&s).map_err(err)?;
    }
    daemon::set_enabled(enabled).map_err(err)
}

#[derive(Serialize)]
struct StartupButton {
    key: String,
    device: Option<String>,
}

/// Taste (und Scanner), mit der der Wächter die App gestartet hat.
#[tauri::command]
fn startup_button() -> Option<StartupButton> {
    daemon::startup_button().map(|(key, device)| StartupButton { key, device })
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
    /// Farbfilter abweichend vom Scanmodus (Taste „Schwarzweiß-PDF“)
    filter: Option<ColorMode>,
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
        let mut skipped = 0u32;
        let adf = args.source.as_deref().map(sane::source_is_adf).unwrap_or(false);
        let (orient, skip_blank) = {
            let s = state.settings.lock().unwrap();
            (s.auto_orient && ocr::features().orient, s.skip_blank)
        };
        let card = args.format == "card";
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
                if let Some(f) = args.filter {
                    let mut e = page.defaults.clone();
                    e.color = f;
                    page.set_defaults(e);
                }
                if !card {
                    if adf && skip_blank && page.is_blank().unwrap_or(false) {
                        skipped += 1;
                        let _ = std::fs::remove_file(&page.original);
                        return;
                    }
                    if orient {
                        let _ = page.auto_orient(&state.tmpdir);
                    }
                    if args.format == "auto" {
                        let _ = page.auto_crop();
                    }
                }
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
        if skipped > 0 {
            let _ = app2.emit("scan-skipped", skipped);
        }
        match (res, page_err) {
            (Ok(_), None) if new_pages.is_empty() && skipped > 0 => {
                Err("Es wurden nur leere Seiten eingezogen.".into())
            }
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
    reset_buttons(&state);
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

/// Vorlage auf dem Glas erkennen (für das Zuschnitt-Werkzeug).
#[tauri::command]
async fn detect_crop(app: AppHandle, id: u64) -> Result<Option<[f32; 4]>, String> {
    blocking(move || {
        let page = app.state::<AppState>().page(id)?;
        let mut p = page.lock().unwrap();
        p.detect_crop().map_err(err)
    })
    .await
}

/// Ausweiskopie: Karten aus beiden Scans ausschneiden, untereinander auf
/// eine A4-Seite setzen; die beiden Einzelscans fallen weg.
#[tauri::command]
async fn compose_card(app: AppHandle, front: u64, back: u64) -> Result<PageInfo, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let load = |id: u64| -> Result<(RgbImageOwned, u32), String> {
            let page = state.page(id)?;
            let p = page.lock().unwrap();
            let img = image::open(&p.original).map_err(err)?.to_rgb8();
            Ok((analyze::cut_card(&img, p.dpi), p.dpi))
        };
        let (f, dpi) = load(front)?;
        let (b, _) = load(back)?;
        let sheet = analyze::compose_card(&f, &b, dpi);
        let n = state.next_batch.fetch_add(1, Ordering::SeqCst);
        let path = state.tmpdir.join(format!("ausweis_{n:03}.png"));
        sheet.save(&path).map_err(err)?;
        drop(sheet);
        let id = state.next_id.fetch_add(1, Ordering::SeqCst);
        let mut page = Page::new(id, path, "a4".into(), dpi, "Color");
        // Karten sind bunt: kein „Papier weiß“, sonst verblasst das Motiv
        let mut e = page.defaults.clone();
        e.autowhite = false;
        page.set_defaults(e);
        page.thumb_jpeg().map_err(err)?;
        let info = page.info();
        for old in [front, back] {
            remove_page(&state, old);
        }
        state.pages.lock().unwrap().insert(id, Arc::new(Mutex::new(page)));
        state.order.lock().unwrap().push(id);
        Ok(info)
    })
    .await
}

type RgbImageOwned = image::RgbImage;

#[tauri::command]
async fn reorder_pages(state: State<'_, AppState>, order: Vec<u64>) -> Result<(), String> {
    let pages = state.pages.lock().unwrap();
    *state.order.lock().unwrap() = order.into_iter().filter(|id| pages.contains_key(id)).collect();
    Ok(())
}

fn remove_page_files(page: &Page) {
    let _ = std::fs::remove_file(&page.original);
}

fn remove_page(state: &AppState, id: u64) {
    state.order.lock().unwrap().retain(|x| *x != id);
    let removed = state.pages.lock().unwrap().remove(&id);
    if let Some(p) = removed {
        remove_page_files(&p.lock().unwrap());
    }
}

#[tauri::command]
async fn delete_page(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    remove_page(&state, id);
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

/// Wie das PDF entsteht.
#[derive(Default)]
struct PdfOptions {
    /// Drucken: alle Seiten auf dieses Papier, `fill` = Blatt füllen
    print_paper: Option<((f32, f32), bool)>,
    /// erkannter Text je Seite (Texterkennung)
    text: Option<Vec<Vec<ocr::Line>>>,
    compact: bool,
}

/// Texterkennung für alle Seiten, parallel (je Seite ein Tesseract-Prozess).
/// Meldet den Fortschritt als `pdf-progress`.
fn ocr_pages(app: &AppHandle, state: &AppState, pages: &[Shared<Page>], lang: &str) -> Vec<Vec<ocr::Line>> {
    let total = pages.len();
    let done = AtomicUsize::new(0);
    let _ = app.emit("pdf-progress", (0, total));
    let current = state.order.lock().unwrap().last().copied();
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 4);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build();
    let run = || {
        pages
            .par_iter()
            .map(|page| {
                let prepared = {
                    let mut p = page.lock().unwrap();
                    let r = p.ocr_image(300);
                    if Some(p.id) != current {
                        p.release_full();
                    }
                    r
                };
                let lines = prepared
                    .ok()
                    .and_then(|(img, dpi, back)| {
                        ocr::recognize(&img, dpi, lang, &state.tmpdir).ok().map(|mut lines| {
                            for l in &mut lines {
                                l.top *= back;
                                l.height *= back;
                                for w in &mut l.words {
                                    w.left *= back;
                                    w.width *= back;
                                }
                            }
                            lines
                        })
                    })
                    .unwrap_or_default();
                let n = done.fetch_add(1, Ordering::SeqCst) + 1;
                let _ = app.emit("pdf-progress", (n, total));
                lines
            })
            .collect()
    };
    match pool {
        Ok(pool) => pool.install(run),
        Err(_) => run(),
    }
}

/// Baut das PDF. Beim Speichern gilt: Haben alle Seiten dasselbe
/// (unbeschnittene) Format, ist die PDF-Seite exakt dieses Format; sonst die
/// natürliche Größe je Seite. Gibt das gemeinsame CUPS-Medium zurück.
fn build_pdf(state: &AppState, pages: &[Shared<Page>], target: &std::path::Path, opts: PdfOptions) -> Result<Option<&'static str>, String> {
    let formats: Vec<Option<String>> = pages
        .iter()
        .map(|p| p.lock().unwrap().output_format().map(str::to_string))
        .collect();
    let common = match formats.first() {
        Some(Some(f)) if formats.iter().all(|x| x.as_deref() == Some(f.as_str())) => Some(f.clone()),
        _ => None,
    };
    let (paper, fill, media) = match opts.print_paper {
        Some((paper, fill)) => {
            let media = if paper.0 > 212.0 { "Letter" } else { "A4" };
            (Some(paper), fill, Some(media))
        }
        None => (common.as_deref().map(settings::paper_for), true, common.as_deref().map(settings::cups_media)),
    };
    let mut text = opts.text;
    let current = state.order.lock().unwrap().last().copied();
    let file = std::fs::File::create(target).map_err(|e| format!("Datei nicht schreibbar: {e}"))?;
    let out = std::io::BufWriter::new(file);
    pdf::write_pdf(
        pages.len(),
        |i| {
            let mut p = pages[i].lock().unwrap();
            let image = p.render_full()?;
            let mut page = pdf::PdfPage::new(image, p.edits.color, p.dpi, paper);
            page.fill = fill;
            page.compact = opts.compact;
            if let Some(t) = text.as_mut() {
                page.text = std::mem::take(&mut t[i]);
            }
            if Some(p.id) != current {
                p.release_full();
            }
            Ok(page)
        },
        out,
    )
    .map_err(err)?;
    Ok(media)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveArgs {
    path: String,
    ids: Option<Vec<u64>>,
    #[serde(default)]
    ocr: bool,
    #[serde(default)]
    compact: bool,
}

#[tauri::command]
async fn save_pdf(app: AppHandle, args: SaveArgs) -> Result<String, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let mut path = PathBuf::from(&args.path);
        if path.extension().map(|e| !e.eq_ignore_ascii_case("pdf")).unwrap_or(true) {
            path.set_extension("pdf");
        }
        let pages = state.ordered(args.ids)?;
        let lang = ocr::features().ocr_lang.filter(|_| args.ocr);
        let text = lang.map(|l| ocr_pages(&app, &state, &pages, &l));
        build_pdf(&state, &pages, &path, PdfOptions { text, compact: args.compact, ..Default::default() })?;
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
    /// "actual" (100 %) | "fill" (Blatt füllen)
    #[serde(default)]
    scale: String,
    #[serde(default)]
    nup: u32,
    #[serde(default)]
    duplex: bool,
}

#[tauri::command]
async fn print(app: AppHandle, args: PrintArgs) -> Result<(), String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let pages = state.ordered(args.ids)?;
        let n = state.next_batch.fetch_add(1, Ordering::SeqCst);
        let pdf_path = state.tmpdir.join(format!("druck_{n:03}.pdf"));
        // Gedruckt wird immer auf A4 (bzw. Letter, wenn alles Letter ist)
        let letter = pages.iter().all(|p| p.lock().unwrap().format == "letter");
        let paper = if letter { settings::format_dims("letter") } else { settings::format_dims("a4") };
        let opts = PdfOptions { print_paper: Some((paper, args.scale == "fill")), ..Default::default() };
        let media = build_pdf(&state, &pages, &pdf_path, opts)?;
        let job = printing::PrintJob {
            printer: &args.printer,
            copies: args.copies,
            media,
            quality: args.quality,
            nup: args.nup.clamp(1, 2),
            duplex: args.duplex,
        };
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

/// Tasten-Wächter ohne Fenster (`copyscan-linux --buttons-daemon`).
pub fn buttons_daemon() {
    daemon::run()
}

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
                buttons: Mutex::new(HashMap::new()),
            });
            // Wächter pausiert, solange die App offen ist
            daemon::mark_gui(true);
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
            printer_duplex,
            features,
            poll_buttons,
            set_button_daemon,
            startup_button,
            detect_crop,
            compose_card,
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
                daemon::mark_gui(false);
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
            |_| Ok(pdf::PdfPage::new(img.clone(), imaging::ColorMode::Color, 300, Some((210.0, 297.0)))),
            file,
        )
        .unwrap();
        let size = std::fs::metadata(&pdf_path).unwrap().len();
        println!("PDF: {} KB -> {}", size / 1024, pdf_path.display());
    }
}

/// Texterkennung mit echtem Tesseract:
/// `COPYSCAN_OCR_SAMPLE=seite.png cargo test ocr_live -- --ignored --nocapture`
#[cfg(test)]
mod ocr_live {
    use super::*;

    #[test]
    #[ignore]
    fn ocr_live() {
        let Ok(path) = std::env::var("COPYSCAN_OCR_SAMPLE") else { return };
        let tmp = std::env::temp_dir();
        println!("{:?}", ocr::features());
        let mut page = Page::new(1, path.into(), "a4".into(), 300, "Color");
        let t = std::time::Instant::now();
        page.auto_orient(&tmp).unwrap();
        println!("Ausrichtung: {}° in {:?}", page.edits.rotation, t.elapsed());
        let t = std::time::Instant::now();
        let (img, dpi, back) = page.ocr_image(300).unwrap();
        let lang = ocr::features().ocr_lang.unwrap();
        let lines = ocr::recognize(&img, dpi, &lang, &tmp).unwrap();
        println!("OCR ({lang}): {} Zeilen in {:?}", lines.len(), t.elapsed());
        assert_eq!(back, 1.0);
        for compact in [false, true] {
            let img = page.render_full().unwrap();
            let mut p = pdf::PdfPage::new(img, page.edits.color, 300, Some((210.0, 297.0)));
            p.text = lines.clone();
            p.compact = compact;
            let out = tmp.join(format!("copyscan_ocr_{compact}.pdf"));
            pdf::write_pdf(1, |_| Ok(p.clone()), std::fs::File::create(&out).unwrap()).unwrap();
            println!("PDF kompakt={compact}: {} KB -> {}", std::fs::metadata(&out).unwrap().len() / 1024, out.display());
        }
    }
}
