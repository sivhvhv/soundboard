#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clip;
mod config;
mod devices;
mod dsp;
mod engine;
mod keys;
mod theme;
mod tray;
mod ui;

use eframe::egui;

fn main() -> eframe::Result {
    // There is no console, so leave a note behind if something goes badly wrong.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = std::fs::create_dir_all(config::dir());
        let _ = std::fs::write(config::dir().join("crash.txt"), info.to_string());
        default_hook(info);
    }));

    if already_running() {
        return Ok(());
    }

    let viewport = egui::ViewportBuilder::default()
        .with_title(TITLE)
        .with_inner_size([1160.0, 760.0])
        .with_min_inner_size([900.0, 620.0])
        .with_icon(theme::icon());
    eframe::run_native(
        TITLE,
        eframe::NativeOptions { viewport, centered: true, ..Default::default() },
        Box::new(|cc| Ok(Box::new(ui::App::new(cc)))),
    )
}

const TITLE: &str = "Soundboard";

/// Two copies would play every sound twice. Bring the first one forward instead.
fn already_running() -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SW_RESTORE, SetForegroundWindow, ShowWindow};
    use windows::core::{HSTRING, w};
    if std::env::var_os("SOUNDBOARD_DIR").is_some() {
        return false; // separate settings, separate app
    }
    unsafe {
        // The handle is left open on purpose: it marks this process as the running one.
        let mutex = CreateMutexW(None, false, w!("Local\\SoundboardSingleInstance"));
        if mutex.is_err() || GetLastError() != ERROR_ALREADY_EXISTS {
            return false;
        }
        if tray::show_running_app() {
            return true;
        }
        if let Ok(window) = FindWindowW(None, &HSTRING::from(TITLE)) {
            let _ = ShowWindow(window, SW_RESTORE);
            let _ = SetForegroundWindow(window);
        }
        true
    }
}
