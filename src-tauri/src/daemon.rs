//! Tasten-Wächter: fragt die Scannertasten ab, während die App geschlossen
//! ist, und startet sie bei einem Tastendruck (`copyscan-linux --button <Taste>`).
//!
//! Läuft als eigener Prozess ohne Fenster (`--buttons-daemon`), gestartet über
//! den Autostart der Sitzung. Ist die App offen, pausiert er – dann fragt sie
//! selbst ab und das Gerät bleibt frei.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::sane::{self, ButtonTracker};
use crate::settings::{config_dir, Store};

const AUTOSTART_FILE: &str = "copyscan-buttons.desktop";

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

fn pid_file(name: &str) -> PathBuf {
    runtime_dir().join(format!("copyscan-{name}.pid"))
}

/// Läuft der in der PID-Datei genannte CopyScan-Prozess noch?
fn alive(name: &str) -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(pid_file(name)).ok()?.trim().parse().ok()?;
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    String::from_utf8_lossy(&cmd).to_lowercase().contains("copyscan").then_some(pid)
}

/// Die App meldet sich an und ab, damit der Wächter weiß, wann er ruhen muss.
pub fn mark_gui(running: bool) {
    let f = pid_file("gui");
    if running {
        let _ = std::fs::write(f, std::process::id().to_string());
    } else {
        let _ = std::fs::remove_file(f);
    }
}

/// Programm, das gestartet wird: das AppImage selbst (bleibt nach Updates
/// gültig), sonst die laufende Programmdatei.
fn program() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok())
}

fn spawn(args: &[&str]) {
    if let Some(p) = program() {
        let _ = Command::new(p)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

fn autostart_path() -> PathBuf {
    config_dir().parent().map(|p| p.join("autostart")).unwrap_or_default().join(AUTOSTART_FILE)
}

/// Wächter ein- oder ausschalten: Autostart-Eintrag anlegen bzw. löschen und
/// den Prozess sofort starten bzw. beenden.
pub fn set_enabled(on: bool) -> std::io::Result<()> {
    let path = autostart_path();
    if on {
        let prog = program().ok_or_else(|| std::io::Error::other("Programmpfad unbekannt"))?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(
            &path,
            format!(
                "[Desktop Entry]\nType=Application\nName=CopyScan Scannertasten\n\
                 Comment=Startet CopyScan über die Tasten am Scanner\n\
                 Exec=\"{}\" --buttons-daemon\nIcon=copyscan-linux\nTerminal=false\nNoDisplay=true\n\
                 X-GNOME-Autostart-enabled=true\n",
                prog.display()
            ),
        )?;
        if alive("daemon").is_none() {
            spawn(&["--buttons-daemon"]);
        }
    } else {
        let _ = std::fs::remove_file(path);
        if let Some(pid) = alive("daemon") {
            let _ = Command::new("kill").arg(pid.to_string()).status();
        }
    }
    Ok(())
}

pub fn run() {
    if alive("daemon").is_some() {
        return; // läuft schon
    }
    let _ = std::fs::write(pid_file("daemon"), std::process::id().to_string());
    let store = Store::new(config_dir());
    let mut trackers: std::collections::HashMap<String, ButtonTracker> = Default::default();
    loop {
        std::thread::sleep(Duration::from_millis(1500));
        let s = store.load();
        if !s.button_daemon {
            break;
        }
        if alive("gui").is_some() {
            // App offen: sie fragt selbst ab; danach neu einpendeln
            trackers.clear();
            continue;
        }
        // jeder USB-Scanner mit belegten Tasten
        let devices: Vec<(&String, &std::collections::BTreeMap<String, String>)> = s
            .scanner_buttons
            .iter()
            .filter(|(d, m)| !m.is_empty() && !sane::is_network(d))
            .collect();
        trackers.retain(|d, _| devices.iter().any(|(x, _)| *x == d));
        for (device, map) in devices {
            let tracker = trackers.entry(device.clone()).or_default();
            tracker.set_numbered(map.keys().any(|k| k.contains("-t")));
            let Some(values) = sane::read_buttons(device) else {
                tracker.reset(); // nicht angeschlossen
                continue;
            };
            let Some(key) = tracker.update(values) else { continue };
            if matches!(map.get(&key).map(String::as_str), None | Some("none")) {
                continue;
            }
            spawn(&["--button", &key, "--device", device]);
            // App starten lassen, bevor wieder abgefragt wird
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(500));
                if alive("gui").is_some() {
                    break;
                }
            }
            break;
        }
    }
    let _ = std::fs::remove_file(pid_file("daemon"));
}

fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// Taste und Scanner, mit denen der Wächter die App gestartet hat
/// (`--button <Taste> --device <Gerät>`).
pub fn startup_button() -> Option<(String, Option<String>)> {
    arg("--button").map(|k| (k, arg("--device")))
}
