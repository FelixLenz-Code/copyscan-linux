//! Scanner über SANEs `scanimage`.
//!
//! Bewusst die CLI statt libsane: Sie ist auf jedem System mit sane-utils
//! vorhanden, braucht keine Header zum Bauen und isoliert Abstürze einzelner
//! Backends vom App-Prozess.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Source {
    /// SANE-Name, so wie er an `--source` geht
    pub id: String,
    pub label: String,
    pub adf: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Capabilities {
    pub sources: Vec<Source>,
    pub resolutions: Vec<u32>,
    /// verfügbare Modi in SANE-Schreibweise (Color/Gray/Lineart)
    pub modes: Vec<String>,
    /// Gerät meldet seine Tasten (z. B. pixma: button-1/button-2/target)
    pub buttons: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanRequest {
    pub device: String,
    pub source: Option<String>,
    pub resolution: u32,
    pub mode: String,
    pub width_mm: f32,
    pub height_mm: f32,
}

/// Läuft mit Zeitlimit; `scanimage` kann bei hängenden Netzwerk-Backends
/// sonst beliebig lange blockieren.
fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<String> {
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let start = std::time::Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let buf = reader.join().unwrap_or_default();
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Geräte, die keine Dokumentenscanner sind (Webcams über v4l), ausblenden.
fn is_document_scanner(id: &str) -> bool {
    !id.starts_with("v4l:")
}

fn parse_devices(out: &str) -> Vec<Device> {
    let re = Regex::new(r"device `([^']+)' is an? (.+)").unwrap();
    re.captures_iter(out)
        .map(|c| Device { id: c[1].to_string(), name: tidy_name(c[2].trim()) })
        .filter(|d| is_document_scanner(&d.id))
        .collect()
}

/// Aufräumen und sortieren: eSCL und airscan melden dasselbe Netzwerkgerät
/// oft doppelt (das native escl-Backend gewinnt); lokale USB-Scanner zuerst,
/// denn sie sind meist der gemeinte Kopierer.
pub fn tidy_devices(mut devices: Vec<Device>) -> Vec<Device> {
    if devices.iter().any(|d| d.id.starts_with("escl:")) {
        devices.retain(|d| !d.id.starts_with("airscan:"));
    }
    let mut seen = std::collections::HashSet::new();
    devices.retain(|d| seen.insert(d.id.clone()));
    devices.sort_by_key(|d| is_network(&d.id));
    devices
}

const SANE_DIR: &str = "/etc/sane.d";

/// Backends aus dll.conf und dll.d/ (ohne Webcam-Backends).
fn backends() -> Vec<String> {
    let mut files = vec![PathBuf::from(SANE_DIR).join("dll.conf")];
    if let Ok(rd) = std::fs::read_dir(PathBuf::from(SANE_DIR).join("dll.d")) {
        files.extend(rd.flatten().map(|e| e.path()));
    }
    let mut out: Vec<String> = Vec::new();
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        for line in text.lines() {
            let name = line.split('#').next().unwrap_or("").trim();
            if !name.is_empty() && name != "v4l" && !out.iter().any(|b| b == name) {
                out.push(name.to_string());
            }
        }
    }
    out
}

/// Sucht Scanner parallel – je SANE-Backend ein eigener `scanimage -L`.
///
/// Ein gemeinsamer Aufruf lädt alle (~80) Backends nacheinander und wartet auf
/// die Netzwerksuche: ~12 s. Einzeln meldet sich ein USB-Scanner nach ~0,5 s;
/// `on_found` wird für jedes Gerät sofort aufgerufen, langsame Netzwerk-
/// Backends laufen im Hintergrund weiter.
pub fn discover(on_found: impl Fn(&Device) + Sync) -> Vec<Device> {
    let list = backends();
    let base = std::env::temp_dir().join(format!("copyscan_sane_{}", std::process::id()));
    if list.is_empty() || std::fs::create_dir_all(&base).is_err() {
        // Kein lesbares dll.conf: klassisch alles auf einmal
        let out = run_with_timeout(Command::new("scanimage").arg("-L"), Duration::from_secs(60))
            .unwrap_or_default();
        let devs = tidy_devices(parse_devices(&out));
        devs.iter().for_each(&on_found);
        return devs;
    }
    let queue = Mutex::new(list);
    let found: Mutex<Vec<Device>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..12 {
            scope.spawn(|| loop {
                let Some(backend) = queue.lock().unwrap().pop() else { break };
                let dir = base.join(&backend);
                if std::fs::create_dir_all(dir.join("dll.d")).is_err()
                    || std::fs::write(dir.join("dll.conf"), format!("{backend}\n")).is_err()
                {
                    continue;
                }
                // Abschließender Doppelpunkt: Backend-eigene Konfiguration
                // (pixma.conf …) weiter aus den Standardordnern lesen.
                let cfg = format!("{}:", dir.display());
                let out = run_with_timeout(
                    Command::new("scanimage").arg("-L").env("SANE_CONFIG_DIR", cfg),
                    Duration::from_secs(30),
                )
                .unwrap_or_default();
                for d in parse_devices(&out) {
                    let mut f = found.lock().unwrap();
                    if !f.iter().any(|x| x.id == d.id) {
                        on_found(&d);
                        f.push(d);
                    }
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&base);
    tidy_devices(found.into_inner().unwrap())
}

pub fn is_network(id: &str) -> bool {
    id.starts_with("escl:") || id.starts_with("airscan:") || id.starts_with("net:") || id.contains(":net")
}

/// "CANON Canoscan 8800F multi-function peripheral" -> "Canon CanoScan 8800F"
fn tidy_name(raw: &str) -> String {
    let mut s = raw.to_string();
    for suffix in [" multi-function peripheral", " flatbed scanner", " virtual device", " scanner", " platen,adf", " platen", " adf"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.to_string();
        }
    }
    let s = s.replace("CANON Canoscan", "Canon CanoScan");
    // doppelte Modellnamen ("Brother MFC-J5910DW MFC-J5910DW") zusammenfassen
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut out: Vec<&str> = Vec::new();
    for w in words {
        if !out.contains(&w) {
            out.push(w);
        }
    }
    out.join(" ")
}

pub fn source_is_adf(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("adf") || n.contains("feeder") || n.contains("duplex")
}

fn source_label(name: &str) -> String {
    let n = name.to_lowercase();
    if n.contains("duplex") {
        "Einzug, beidseitig".into()
    } else if source_is_adf(name) {
        "Einzug".into()
    } else if n.contains("flatbed") || n.contains("platen") {
        "Glas".into()
    } else if n.contains("transparency") || n.contains("negative") || n.contains("film") {
        "Film".into()
    } else {
        name.to_string()
    }
}

/// Liest Quellen, Auflösungen und Modi aus `scanimage -A`.
pub fn probe(device: &str) -> Capabilities {
    let out = run_with_timeout(
        Command::new("scanimage").args(["-A", "-d", device]),
        Duration::from_secs(40),
    )
    .unwrap_or_default();
    parse_capabilities(&out)
}

fn option_values(out: &str, opt: &str) -> Option<String> {
    let re = Regex::new(&format!(r"(?m)^\s*--{opt}\s+([^\[\n]+)")).unwrap();
    re.captures(out).map(|c| c[1].trim().to_string())
}

fn parse_capabilities(out: &str) -> Capabilities {
    let sources = option_values(out, "source")
        .map(|v| {
            v.split('|')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Source { id: s.into(), label: source_label(s), adf: source_is_adf(s) })
                .collect()
        })
        .unwrap_or_default();

    const WANTED: [u32; 4] = [150, 300, 600, 1200];
    let resolutions = option_values(out, "resolution")
        .map(|v| {
            let v = v.trim_end_matches("dpi");
            if let Some((lo, hi)) = v.split_once("..") {
                // Bereich, z. B. "50..1200"
                let lo: u32 = lo.trim().parse().unwrap_or(0);
                let hi: u32 = hi.split(|c: char| !c.is_ascii_digit()).next().and_then(|x| x.parse().ok()).unwrap_or(0);
                WANTED.iter().copied().filter(|r| *r >= lo && *r <= hi).collect::<Vec<_>>()
            } else {
                let list: Vec<u32> = v.split('|').filter_map(|x| x.trim().parse().ok()).collect();
                WANTED.iter().copied().filter(|r| list.contains(r)).collect()
            }
        })
        .filter(|v: &Vec<u32>| !v.is_empty())
        .unwrap_or_else(|| WANTED.to_vec());

    let modes = option_values(out, "mode")
        .map(|v| {
            let avail: Vec<String> = v.split('|').map(|s| s.trim().to_string()).collect();
            ["Color", "Gray", "Lineart"]
                .iter()
                .filter(|m| avail.iter().any(|a| a.eq_ignore_ascii_case(m)))
                .map(|m| m.to_string())
                .collect::<Vec<_>>()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| vec!["Color".into(), "Gray".into(), "Lineart".into()]);

    let buttons = out.contains("--button-1") || out.contains("--target");
    Capabilities { sources, resolutions, modes, buttons }
}

/// Wert einer Option aus `scanimage -A`: die erste eckige Klammer, die kein
/// Vermerk wie [read-only] ist.
fn current_value(out: &str, opt: &str) -> Option<String> {
    let line = out.lines().find(|l| {
        let t = l.trim_start();
        t.starts_with(&format!("--{opt}[")) || t.starts_with(&format!("--{opt} "))
    })?;
    let re = Regex::new(r"\[([^\]]*)\]").unwrap();
    let found = re
        .captures_iter(line)
        .map(|c| c[1].trim().to_string())
        .find(|v| !matches!(v.as_str(), "read-only" | "inactive" | "hardware" | "advanced" | "=(yes|no)"));
    found
}

/// Rohwerte der Tastenoptionen (pixma: button-1, button-2, target).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ButtonValues {
    pub button1: u32,
    pub button2: u32,
    pub target: u32,
}

impl ButtonValues {
    /// Kennung der Taste, z. B. "b1-t3"; `None`, wenn nichts gedrückt ist.
    pub fn key(&self) -> Option<String> {
        let b = if self.button1 != 0 { 1 } else if self.button2 != 0 { 2 } else { return None };
        Some(if self.target != 0 { format!("b{b}-t{}", self.target) } else { format!("b{b}") })
    }
}

/// Liest die Tasten des Scanners (`scanimage -A`, ~0,9 s beim 8800F).
pub fn read_buttons(device: &str) -> Option<ButtonValues> {
    let out = run_with_timeout(Command::new("scanimage").args(["-A", "-d", device]), Duration::from_secs(15)).ok()?;
    parse_buttons(&out)
}

fn parse_buttons(out: &str) -> Option<ButtonValues> {
    let num = |opt: &str| -> Option<u32> {
        current_value(out, opt).map(|v| match v.to_lowercase().as_str() {
            "yes" | "true" => 1,
            "no" | "false" => 0,
            x => x.parse().unwrap_or(0),
        })
    };
    let button1 = num("button-1");
    let button2 = num("button-2");
    if button1.is_none() && button2.is_none() {
        return None;
    }
    Some(ButtonValues { button1: button1.unwrap_or(0), button2: button2.unwrap_or(0), target: num("target").unwrap_or(0) })
}

/// Erkennt Tastendrücke an der *Änderung* der Werte.
///
/// Am CanoScan 8800F gemessen:
/// - pixma hält einen Druck über mehrere Abfragen fest und liest ihn dabei
///   mitunter flackernd (target 1 → 0 → 1). Derselbe Druck darf nur einmal
///   zählen, daher eine kurze Sperre je Taste.
/// - Echte Tasten tragen eine Nummer in `target` (1, 4, 5, 6, 7). Etwa alle
///   20 s meldet der Treiber zusätzlich „button-1“ mit target 0 – eine
///   Statusmeldung des Scanners, keine Taste. Sobald ein Gerät Nummern
///   liefert, werden Meldungen ohne Nummer ignoriert. Scanner ohne Nummern
///   (nur zwei Tasten) funktionieren weiter über button-1/button-2.
#[derive(Default)]
pub struct ButtonTracker {
    prev: Option<ButtonValues>,
    /// Gerät liefert Tastennummern (target)
    numbered: bool,
    last: Option<(String, std::time::Instant)>,
}

impl ButtonTracker {
    /// Ausgangslage neu einlesen (nach Scan, Gerätewechsel …).
    pub fn reset(&mut self) {
        self.prev = None;
    }

    /// Vorwissen: Das Gerät liefert Tastennummern (z. B. aus der Belegung).
    pub fn set_numbered(&mut self, yes: bool) {
        self.numbered |= yes;
    }

    pub fn update(&mut self, now: ButtonValues) -> Option<String> {
        let changed = matches!(&self.prev, Some(p) if *p != now);
        self.prev = Some(now.clone());
        if now.target != 0 {
            self.numbered = true;
        }
        if !changed || (self.numbered && now.target == 0) {
            return None;
        }
        let key = now.key()?;
        if let Some((k, t)) = &self.last {
            if *k == key && t.elapsed() < Duration::from_secs(4) {
                return None; // derselbe Druck, flackernd nachgelesen
            }
        }
        self.last = Some((key.clone(), std::time::Instant::now()));
        Some(key)
    }
}

/// Laufender Scan, damit er abgebrochen werden kann.
#[derive(Default, Clone)]
pub struct ScanHandle(Arc<Mutex<Option<Child>>>);

impl ScanHandle {
    pub fn cancel(&self) -> bool {
        if let Some(child) = self.0.lock().unwrap().as_mut() {
            let _ = child.kill();
            return true;
        }
        false
    }
}

pub enum ScanEvent {
    Progress(f32),
    /// ADF: Seite n wird gerade eingezogen
    Feeding(u32),
    PageDone(PathBuf),
}

fn base_args(req: &ScanRequest) -> Vec<String> {
    let mut args = vec![
        "-d".into(),
        req.device.clone(),
        "--resolution".into(),
        req.resolution.to_string(),
        "--mode".into(),
        req.mode.clone(),
        "--format=png".into(),
        "-x".into(),
        format!("{}", req.width_mm),
        "-y".into(),
        format!("{}", req.height_mm),
        "--progress".into(),
    ];
    if let Some(src) = &req.source {
        args.push("--source".into());
        args.push(src.clone());
    }
    args
}

/// Scannt eine Seite (Glas) oder alle Blätter im Einzug. Ruft `on_event` für
/// Fortschritt und jede fertige Seite. Gibt die Seitenzahl zurück.
pub fn scan(
    req: &ScanRequest,
    prefix: &Path,
    handle: &ScanHandle,
    mut on_event: impl FnMut(ScanEvent),
) -> Result<usize> {
    let adf = req.source.as_deref().map(source_is_adf).unwrap_or(false);
    let prefix_str = prefix.to_string_lossy().to_string();
    let mut cmd = Command::new("scanimage");
    cmd.args(base_args(req));
    let single_path = PathBuf::from(format!("{prefix_str}001.png"));
    if adf {
        cmd.arg(format!("--batch={prefix_str}%03d.png"));
        cmd.stdout(Stdio::null());
    } else {
        cmd.stdout(Stdio::from(std::fs::File::create(&single_path)?));
    }
    cmd.stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| anyhow!("scanimage nicht startbar: {e}"))?;
    let mut stderr = child.stderr.take().unwrap();
    *handle.0.lock().unwrap() = Some(child);

    // stderr enthält "Progress: 12.3%" (mit \r getrennt) und im Batch-Modus
    // "Scanning page 2" / "Scanned page 2. (scanner status = 5)".
    let re_prog = Regex::new(r"Progress:\s*([\d.]+)%").unwrap();
    let re_feed = Regex::new(r"Scanning page (\d+)").unwrap();
    let re_done = Regex::new(r"Scanned page (\d+)").unwrap();
    let mut log = String::new();
    let mut pending = String::new();
    let mut emitted: Vec<PathBuf> = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        let n = stderr.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        pending.push_str(&String::from_utf8_lossy(&buf[..n]));
        while let Some(pos) = pending.find(['\r', '\n']) {
            let line: String = pending.drain(..=pos).collect();
            let line = line.trim();
            if let Some(c) = re_prog.captures(line) {
                if let Ok(p) = c[1].parse::<f32>() {
                    on_event(ScanEvent::Progress(p));
                }
            } else if let Some(c) = re_feed.captures(line) {
                on_event(ScanEvent::Feeding(c[1].parse().unwrap_or(1)));
            } else if let Some(c) = re_done.captures(line) {
                let n: u32 = c[1].parse().unwrap_or(1);
                let p = PathBuf::from(format!("{prefix_str}{n:03}.png"));
                if p.exists() && !emitted.contains(&p) {
                    emitted.push(p.clone());
                    on_event(ScanEvent::PageDone(p));
                }
            } else if !line.is_empty() {
                log.push_str(line);
                log.push('\n');
            }
        }
    }
    let status = {
        let mut guard = handle.0.lock().unwrap();
        let status = guard.as_mut().map(|c| c.wait()).transpose()?;
        *guard = None;
        status
    };
    let ok = status.map(|s| s.success()).unwrap_or(false);
    let killed = status.map(|s| s.code().is_none()).unwrap_or(false);

    if adf {
        // Verlässlicher als der Rückgabecode (SANE meldet den leeren Einzug
        // als Fehler): entscheidend ist, ob Seiten entstanden sind.
        let mut n = 1;
        loop {
            let p = PathBuf::from(format!("{prefix_str}{n:03}.png"));
            if !p.exists() {
                break;
            }
            if !emitted.contains(&p) && std::fs::metadata(&p).map(|m| m.len() > 0).unwrap_or(false) {
                emitted.push(p.clone());
                on_event(ScanEvent::PageDone(p));
            }
            n += 1;
        }
        if emitted.is_empty() {
            if killed {
                bail!("Abgebrochen.");
            }
            bail!("{}", friendly_error(&log).unwrap_or_else(|| "Kein Blatt eingezogen. Liegt Papier im Einzug?".into()));
        }
        return Ok(emitted.len());
    }

    let size = std::fs::metadata(&single_path).map(|m| m.len()).unwrap_or(0);
    if killed {
        let _ = std::fs::remove_file(&single_path);
        bail!("Abgebrochen.");
    }
    if !ok || size == 0 {
        let _ = std::fs::remove_file(&single_path);
        bail!("{}", friendly_error(&log).unwrap_or_else(|| "Der Scanner hat kein Bild geliefert.".into()));
    }
    on_event(ScanEvent::Progress(100.0));
    on_event(ScanEvent::PageDone(single_path.clone()));
    Ok(1)
}

/// Übersetzt typische SANE-Meldungen in verständliche Sätze.
fn friendly_error(log: &str) -> Option<String> {
    let l = log.to_lowercase();
    let msg = if l.contains("device busy") {
        "Der Scanner ist gerade belegt. Läuft noch ein anderer Scan?"
    } else if l.contains("invalid argument") && l.contains("open of device") {
        "Der Scanner lässt sich nicht öffnen. Ist er eingeschaltet und verbunden?"
    } else if l.contains("document feeder") && (l.contains("out of documents") || l.contains("no more")) {
        "Der Einzug ist leer."
    } else if l.contains("jammed") {
        "Papierstau im Einzug."
    } else if l.contains("cover open") {
        "Der Scannerdeckel ist offen."
    } else {
        let last = log.lines().rev().find(|x| !x.trim().is_empty())?;
        return Some(last.trim().trim_start_matches("scanimage: ").to_string());
    };
    Some(msg.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIXMA: &str = "All options specific to device `pixma:04A91901':
    --resolution auto||75|150|300|600|1200|2400|4800dpi [75]
    --mode auto|Color|Gray|48 bits color|16 bits gray|Lineart [Color]
    --source Flatbed|Transparency Unit [Flatbed]
";

    #[test]
    fn faehigkeiten_8800f() {
        let c = parse_capabilities(PIXMA);
        assert_eq!(c.resolutions, vec![150, 300, 600, 1200]);
        assert_eq!(c.modes, vec!["Color", "Gray", "Lineart"]);
        assert_eq!(c.sources.len(), 2);
        assert_eq!(c.sources[0].label, "Glas");
        assert!(!c.sources[0].adf);
    }

    #[test]
    fn bereich_und_adf() {
        let c = parse_capabilities("    --resolution 50..600dpi [300]\n    --source Flatbed|ADF Duplex [Flatbed]\n");
        assert_eq!(c.resolutions, vec![150, 300, 600]);
        assert!(c.sources[1].adf);
        assert_eq!(c.sources[1].label, "Einzug, beidseitig");
    }

    #[test]
    fn tasten_lesen() {
        let idle = "    --button-update [advanced]\n    --button-1 <int> [0] [read-only]\n    --button-2 <int> [0] [read-only]\n    --target <int> [0] [read-only]\n";
        assert_eq!(parse_buttons(idle).unwrap().key(), None);
        let copy = "    --button-1 <int> [1] [read-only]\n    --button-2 <int> [0] [read-only]\n    --target <int> [3] [read-only]\n";
        assert_eq!(parse_buttons(copy).unwrap().key().as_deref(), Some("b1-t3"));
        let yesno = "    --button-2[=(yes|no)] [yes] [read-only]\n";
        assert_eq!(parse_buttons(yesno).unwrap().key().as_deref(), Some("b2"));
        assert!(parse_capabilities(copy).buttons);
        assert!(parse_buttons("    --mode Color|Gray [Color]\n").is_none());
    }

    #[test]
    fn tastendruck_nur_bei_aenderung() {
        let v = |b1, t| ButtonValues { button1: b1, button2: 0, target: t };
        let mut tr = ButtonTracker::default();
        assert_eq!(tr.update(v(0, 0)), None); // Ausgangslage
        assert_eq!(tr.update(v(1, 4)).as_deref(), Some("b1-t4"));
        assert_eq!(tr.update(v(1, 4)), None); // festgehalten
        assert_eq!(tr.update(v(0, 0)), None);
        assert_eq!(tr.update(v(1, 5)).as_deref(), Some("b1-t5")); // andere Taste
    }

    #[test]
    fn mitschrift_8800f() {
        // echte Folge vom 8800F: Statusmeldungen (target 0) und ein
        // flackernd gelesener Druck der Taste mit target 1
        let v = |b1, b2, t| ButtonValues { button1: b1, button2: b2, target: t };
        let mut tr = ButtonTracker::default();
        tr.set_numbered(true);
        let seq = [v(0, 0, 0), v(1, 0, 0), v(0, 0, 0), v(1, 0, 4), v(0, 0, 0), v(0, 1, 7), v(0, 0, 0),
                   v(1, 0, 1), v(1, 0, 0), v(1, 0, 1), v(0, 0, 0), v(1, 0, 0), v(0, 0, 0)];
        let got: Vec<String> = seq.into_iter().filter_map(|x| tr.update(x)).collect();
        assert_eq!(got, vec!["b1-t4", "b2-t7", "b1-t1"]);
    }

    #[test]
    fn ohne_nummern_zaehlen_button_1_und_2() {
        let v = |b1, b2| ButtonValues { button1: b1, button2: b2, target: 0 };
        let mut tr = ButtonTracker::default();
        assert_eq!(tr.update(v(0, 0)), None);
        assert_eq!(tr.update(v(1, 0)).as_deref(), Some("b1"));
        assert_eq!(tr.update(v(0, 0)), None);
        assert_eq!(tr.update(v(0, 1)).as_deref(), Some("b2"));
    }

    #[test]
    fn netzwerkgeraete_erkennen() {
        assert!(is_network("brother4:net1;dev0"));
        assert!(is_network("escl:https://192.168.1.19:443"));
        assert!(!is_network("pixma:04A91901"));
    }

    #[test]
    fn namen_aufraeumen() {
        assert_eq!(tidy_name("CANON Canoscan 8800F multi-function peripheral"), "Canon CanoScan 8800F");
        assert_eq!(tidy_name("Brother MFC-J5910DW MFC-J5910DW"), "Brother MFC-J5910DW");
    }
}

/// Live-Messung: `cargo test discover_live -- --ignored --nocapture`
#[cfg(test)]
mod live {
    #[test]
    #[ignore]
    fn discover_live() {
        let t = std::time::Instant::now();
        let all = super::discover(|d| println!("{:>6} ms  {}  ({})", t.elapsed().as_millis(), d.name, d.id));
        println!("fertig nach {} ms: {:?}", t.elapsed().as_millis(), all.iter().map(|d| &d.name).collect::<Vec<_>>());
    }
}

/// Tasten live beobachten: `COPYSCAN_DEVICE=pixma:04A91901 COPYSCAN_POLLS=8 cargo test buttons_live -- --ignored --nocapture`
#[cfg(test)]
mod buttons_live {
    #[test]
    #[ignore]
    fn buttons_live() {
        let Ok(dev) = std::env::var("COPYSCAN_DEVICE") else { return };
        let n: usize = std::env::var("COPYSCAN_POLLS").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
        let mut tr = super::ButtonTracker::default();
        tr.set_numbered(std::env::var("COPYSCAN_NUMBERED").is_ok());
        let mut presses = 0;
        for i in 0..n {
            let v = super::read_buttons(&dev).expect("Tastenwerte");
            let p = tr.update(v.clone());
            presses += p.is_some() as usize;
            println!("{i:>3}: {v:?} -> {p:?}");
        }
        println!("{presses} Druck/Drücke erkannt");
    }
}
