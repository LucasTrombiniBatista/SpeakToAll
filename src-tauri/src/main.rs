// Em build de release não abre o console; em debug ele continua preso ao terminal (cargo run).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    speaktoall_lib::run();
}
