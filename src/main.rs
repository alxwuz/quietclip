#![windows_subsystem = "windows"]

mod app;
mod autostart;
mod config;
mod hotkey;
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
        // Single instance. The handle is intentionally leaked for the process lifetime.
        let mutex = CreateMutexW(None, false, w!("Local\\QuietClip"));
        if mutex.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
        // The game always wins.
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    util::log_init(&util::local_dir());
    if let Err(e) = app::run() {
        log!("fatal: {e}");
    }
}
