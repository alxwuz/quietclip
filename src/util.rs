//! Small helpers: wide strings, known folders, timestamps, file log.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_RoamingAppData, FOLDERID_Videos, KF_FLAG_DEFAULT,
    SHGetKnownFolderPath,
};
use windows::core::{GUID, PCWSTR};

/// NUL-terminated UTF-16 copy of `s`. Keep the Vec alive while the PCWSTR is in use.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn pcwstr(v: &[u16]) -> PCWSTR {
    PCWSTR(v.as_ptr())
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// %APPDATA%\QuietClip (config lives here).
pub fn config_dir() -> PathBuf {
    known_folder(&FOLDERID_RoamingAppData)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("QuietClip")
}

/// %LOCALAPPDATA%\QuietClip (log lives here).
pub fn local_dir() -> PathBuf {
    known_folder(&FOLDERID_LocalAppData)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("QuietClip")
}

/// %USERPROFILE%\Videos\QuietClip — default clip folder.
pub fn default_clips_dir() -> PathBuf {
    known_folder(&FOLDERID_Videos)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("QuietClip")
}

/// Local time as `YYYY-MM-DD_HH-MM-SS` (also used for clip filenames).
pub fn timestamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

// ---- log -------------------------------------------------------------------

static LOG: Mutex<Option<File>> = Mutex::new(None);
const LOG_MAX_BYTES: u64 = 1024 * 1024;

/// Open the log file, rotating it once to `.1` when it exceeds 1 MB.
pub fn log_init(dir: &Path) {
    let _ = fs::create_dir_all(dir);
    let path = dir.join("quietclip.log");
    if fs::metadata(&path).map(|m| m.len() > LOG_MAX_BYTES).unwrap_or(false) {
        let _ = fs::rename(&path, dir.join("quietclip.log.1"));
    }
    if let Ok(f) = OpenOptions::new().create(true).append(true).open(path) {
        *LOG.lock().unwrap() = Some(f);
    }
}

/// Close the log file (before deleting the log folder on uninstall).
pub fn log_close() {
    if let Ok(mut g) = LOG.lock() {
        *g = None;
    }
}

pub fn log(msg: &str) {
    if let Ok(mut g) = LOG.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "{} {}", timestamp(), msg);
        }
    }
}

#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::util::log(&format!($($t)*)) };
}

/// (private bytes, working set) of this process in MB, for diagnostics in the log.
pub fn memory_mb() -> (f64, f64) {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    unsafe {
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb);
    }
    (c.PrivateUsage as f64 / 1e6, c.WorkingSetSize as f64 / 1e6)
}
