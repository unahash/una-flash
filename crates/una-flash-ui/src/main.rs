#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(not(target_os = "android"))]
fn main() -> eframe::Result {
    una_flash_ui::run()
}

#[cfg(target_os = "android")]
fn main() {}
