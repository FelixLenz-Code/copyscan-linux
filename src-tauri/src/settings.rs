//! Dauerhafte Einstellungen als JSON im Konfigurationsordner.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Standard-Scanner; bleibt gespeichert, auch wenn das Gerät gerade fehlt
    pub scanner: Option<String>,
    /// Anzeigename des Standard-Scanners (für „nicht verbunden“)
    pub scanner_name: Option<String>,
    pub printer: Option<String>,
    pub source: Option<String>,
    pub resolution: u32,
    /// SANE-Modus: Color | Gray | Lineart
    pub mode: String,
    /// Papierformat: a4 | a5 | letter | full
    pub format: String,
    /// 3 Entwurf, 4 Normal, 5 Hoch
    pub quality: u8,
    /// system | light | dark
    pub theme: String,
    /// Ordner, in dem zuletzt ein PDF gespeichert wurde
    pub last_dir: Option<String>,
    /// beim Start still nach einer neuen Version auf GitHub sehen
    pub update_check: bool,
    /// PDFs durchsuchbar machen (Texterkennung)
    pub ocr: bool,
    /// PDFs als kompakte JPEG-Variante speichern
    pub pdf_compact: bool,
    /// Seiten nach der Textrichtung drehen
    pub auto_orient: bool,
    /// leere Seiten beim Einzug überspringen
    pub skip_blank: bool,
    /// Tasten am Scanner je Gerät: Geräte-ID -> (Tastenkennung -> Aktion)
    pub scanner_buttons: BTreeMap<String, BTreeMap<String, String>>,
    /// Tasten auch bei geschlossener App abfragen (Wächter im Autostart)
    pub button_daemon: bool,
    /// Drucken: "actual" (100 %) | "fill" (Blatt füllen)
    pub print_scale: String,
    /// Seiten pro Blatt
    pub nup: u32,
    /// beidseitig drucken
    pub duplex: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            scanner: None,
            scanner_name: None,
            printer: None,
            source: None,
            resolution: 300,
            mode: "Color".into(),
            format: "a4".into(),
            quality: 4,
            theme: "system".into(),
            last_dir: None,
            update_check: true,
            ocr: true,
            pdf_compact: false,
            auto_orient: true,
            skip_blank: true,
            scanner_buttons: BTreeMap::new(),
            button_daemon: false,
            print_scale: "actual".into(),
            nup: 1,
            duplex: false,
        }
    }
}

/// Konfigurationsordner wie Tauris `app_config_dir` – auch ohne laufende
/// Tauri-App (für den Tasten-Wächter).
pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    base.join("de.felixlenz.copyscan")
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Store { path: dir.join("settings.json") }
    }

    pub fn load(&self) -> Settings {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, s: &Settings) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
        std::fs::rename(tmp, &self.path)
    }
}

/// Papierformate: (Schlüssel, Breite mm, Höhe mm, CUPS-Medium)
pub const FORMATS: [(&str, f32, f32, &str); 6] = [
    ("a4", 210.0, 297.0, "A4"),
    ("a5", 148.0, 210.0, "A5"),
    ("letter", 216.0, 279.0, "Letter"),
    // ganze Glasfläche; Scanner mit kleinerem Maximum beschneiden selbst
    ("full", 216.0, 297.0, "A4"),
    // ganze Glasfläche, danach auf die erkannte Vorlage zugeschnitten
    ("auto", 216.0, 297.0, "A4"),
    // Ausweiskopie: Bereich in der Glasecke
    ("card", 120.0, 90.0, "A4"),
];

pub fn format_dims(key: &str) -> (f32, f32) {
    FORMATS.iter().find(|f| f.0 == key).map(|f| (f.1, f.2)).unwrap_or((210.0, 297.0))
}

/// Papiergröße fürs PDF: "full"/"auto"/"card" sind keine Papierformate -> A4.
pub fn paper_for(key: &str) -> (f32, f32) {
    match key {
        "a5" | "letter" => format_dims(key),
        _ => (210.0, 297.0),
    }
}

pub fn cups_media(key: &str) -> &'static str {
    FORMATS.iter().find(|f| f.0 == key).map(|f| f.3).unwrap_or("A4")
}
