#![windows_subsystem = "windows"]

mod app;
mod audio;
mod autostart;
mod captest;
mod capture;
mod config;
mod encode;
mod gpu;
mod hotkey;
mod mp4;
mod pipeline;
mod recorder;
mod ring;
mod sound;
mod tray;
#[macro_use]
mod util;

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CreateMutexW, GetCurrentProcess, SetPriorityClass};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::core::w;

fn main() {
    unsafe {
        // Physical pixels for monitor sizes; must happen before any window or capture.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // The game always wins.
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
    }
    util::log_init(&util::local_dir());

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--capture-test") {
        std::process::exit(captest::run(&args[1..]));
    }

    unsafe {
        // Single instance. The handle is intentionally leaked for the process lifetime.
        let mutex = CreateMutexW(None, false, w!("Local\\QuietClip"));
        if mutex.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
    }
    if let Err(e) = app::run() {
        log!("fatal: {e}");
    }
}
