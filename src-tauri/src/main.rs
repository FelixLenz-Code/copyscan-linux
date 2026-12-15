// Im Release unter Windows kein zusätzliches Konsolenfenster (unter Linux ohne Wirkung).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::args().any(|a| a == "--buttons-daemon") {
        // Tasten-Wächter ohne Fenster
        copyscan_lib::buttons_daemon();
        return;
    }
    copyscan_lib::run()
}
