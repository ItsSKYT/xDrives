#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Some(code) = xdrives_lib::try_cli() {
        std::process::exit(code);
    }
    xdrives_lib::run();
}
