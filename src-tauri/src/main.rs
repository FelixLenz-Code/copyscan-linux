// Im Release unter Windows kein zusätzliches Konsolenfenster (unter Linux ohne Wirkung).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    copyscan_lib::run()
}
