//! Hidden window, message loop and tray/hotkey command handling.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::Shell::{NIN_SELECT, NINF_KEY, ShellExecuteW};
use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, GetMessageW,
    HICON, IDYES, KillTimer, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO, MSG, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SW_SHOWNORMAL,
    SetTimer, WINDOW_EX_STYLE, WM_APP, WM_CONTEXTMENU, WM_DESTROY, WM_DISPLAYCHANGE, WM_HOTKEY, WM_TIMER, WNDCLASSW,
    WS_OVERLAPPED,
};
use windows::core::{PCWSTR, Result, w};

use crate::config::{CLIP_LENGTHS, Config};
use crate::tray::{self, Item, WM_TRAY};
use crate::util::{pcwstr, wide};
use crate::recorder::Recorder;
use crate::{autostart, gpu, hotkey, log, sound};

const HOTKEY_SAVE: i32 = 1;
const TIMER_RETRY: usize = 1;
const TIMER_DISPLAY: usize = 2;
/// Retry delays after a failed start or a broken pipeline (device lost, driver update,
/// display off...): quick at first, then every 30 s.
const RETRY_MS: [u32; 4] = [2_000, 5_000, 10_000, 30_000];
/// Display changes arrive in bursts (mode set, then refresh, then DPI); act once settled.
const DISPLAY_SETTLE_MS: u32 = 1_500;
/// Posted from a capture thread when the pipeline breaks for good.
const WM_PIPELINE_FAILED: u32 = WM_APP + 2;

/// Reason passed along with WM_PIPELINE_FAILED.
static FATAL_REASON: Mutex<Option<String>> = Mutex::new(None);

const ID_SAVE: u32 = 100;
const ID_OPEN: u32 = 101;
const ID_MIC: u32 = 102;
const ID_PAUSE: u32 = 103;
const ID_AUTOSTART: u32 = 104;
const ID_QUIT: u32 = 105;
const ID_REMOVE: u32 = 106;
const ID_LEN_BASE: u32 = 200; // + index into CLIP_LENGTHS
const ID_MON_BASE: u32 = 300; // + monitor index

struct App {
    hwnd: HWND,
    cfg: Config,
    cfg_path: PathBuf,
    icon_on: HICON,
    icon_paused: HICON,
    hotkey_ok: bool,
    msg_taskbar_created: u32,
    rec: Recorder,
    error: Option<String>,
    retry_attempt: usize,
    /// When capture last started; the retry backoff only resets after a stable run.
    started_at: std::time::Instant,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

impl App {
    fn icon(&self) -> HICON {
        if self.cfg.paused || !self.rec.is_running() { self.icon_paused } else { self.icon_on }
    }

    fn tip(&self) -> String {
        let state = if self.cfg.paused {
            "paused".to_string()
        } else if let Some(e) = &self.error {
            // Tooltips are capped at 127 chars; keep the reason short.
            format!("not recording, retrying: {}", e.chars().take(60).collect::<String>())
        } else if self.rec.method.starts_with("DXGI") {
            // Measured: any Desktop Duplication session costs ~14% FPS in GPU-bound games,
            // independent of capture rate (it changes how Windows presents every frame).
            format!("recording last {} s\nFallback capture: may cost ~14% game FPS. See README.", self.cfg.clip_seconds)
        } else if self.rec.hdr {
            format!("recording last {} s\nHDR on: colors may look off", self.cfg.clip_seconds)
        } else {
            format!("recording last {} s", self.cfg.clip_seconds)
        };
        let hk = if self.hotkey_ok {
            self.cfg.hotkey.clone()
        } else {
            format!("{} unavailable", self.cfg.hotkey)
        };
        format!("QuietClip {} — {state}\nSave: {hk}", env!("CARGO_PKG_VERSION"))
    }

    /// Callback for the pipeline: runs on a capture thread, so it only posts a message.
    fn fatal_callback(&self) -> crate::pipeline::OnFatal {
        let hwnd = self.hwnd.0 as usize;
        Arc::new(move |reason: String| {
            if let Ok(mut r) = FATAL_REASON.lock() {
                *r = Some(reason);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_PIPELINE_FAILED, WPARAM(0), LPARAM(0));
            }
        })
    }

    fn schedule_retry(&mut self) {
        let ms = RETRY_MS[self.retry_attempt.min(RETRY_MS.len() - 1)];
        self.retry_attempt += 1;
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_RETRY, ms, None);
        }
    }

    /// Tear down and rebuild capture (pipeline broke, display changed, monitor switched).
    fn restart_recording(&mut self) {
        self.rec.stop();
        if !self.cfg.paused {
            self.start_recording();
        } else {
            self.refresh_tray();
        }
    }

    fn refresh_tray(&self) {
        tray::update(self.hwnd, self.icon(), &self.tip());
    }

    fn save_cfg(&self) {
        self.cfg.save(&self.cfg_path);
    }

    /// Start capture; on failure, show why and retry on a timer (fail quiet, no dialogs).
    fn start_recording(&mut self) {
        match self.rec.start(&self.cfg, self.fatal_callback()) {
            Ok(()) => {
                self.error = None;
                self.started_at = std::time::Instant::now();
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_RETRY);
                }
                log!("recording via {}", self.rec.method);
            }
            Err(e) => {
                if self.error.as_deref() != Some(e.as_str()) {
                    log!("recording failed to start: {e}");
                }
                self.error = Some(e);
                self.schedule_retry();
            }
        }
        self.refresh_tray();
    }
}

fn len_label(s: u32) -> String {
    if s < 60 { format!("{s} seconds") } else { format!("{} min", s / 60) }
}

fn show_menu(hwnd: HWND) {
    // Snapshot state, then release the borrow before the modal menu loop.
    let Some(cfg) = with_app(|a| a.cfg.clone()) else { return };
    let monitors = gpu::monitors();
    let mon_labels: Vec<String> = monitors
        .iter()
        .enumerate()
        .map(|(i, m)| format!("Monitor {}: {}×{}{}", i + 1, m.size.0, m.size.1, if m.primary { " (primary)" } else { "" }))
        .collect();
    let selected = (cfg.monitor as usize).min(monitors.len().saturating_sub(1));
    let monitor_items = mon_labels
        .iter()
        .enumerate()
        .map(|(i, l)| Item::Cmd { id: ID_MON_BASE + i as u32, label: l, checked: i == selected })
        .collect();
    let hk = format!("Save clip\t{}", cfg.hotkey);
    let labels: Vec<String> = CLIP_LENGTHS.iter().map(|&s| len_label(s)).collect();
    let lengths = CLIP_LENGTHS
        .iter()
        .zip(&labels)
        .enumerate()
        .map(|(i, (&s, l))| Item::Cmd { id: ID_LEN_BASE + i as u32, label: l, checked: s == cfg.clip_seconds })
        .collect();
    let items = [
        Item::Cmd { id: ID_SAVE, label: &hk, checked: false },
        Item::Cmd { id: ID_OPEN, label: "Open clips folder", checked: false },
        Item::Sep,
        Item::Cmd { id: ID_MIC, label: "Record microphone", checked: cfg.mic },
        Item::Sub { label: "Clip length", items: lengths },
        Item::Sub { label: "Monitor", items: monitor_items },
        Item::Cmd { id: ID_PAUSE, label: "Pause", checked: cfg.paused },
        Item::Cmd { id: ID_AUTOSTART, label: "Start with Windows", checked: cfg.autostart },
        Item::Sep,
        Item::Cmd { id: ID_REMOVE, label: "Remove QuietClip…", checked: false },
        Item::Cmd { id: ID_QUIT, label: "Quit", checked: false },
    ];
    let cmd = tray::popup(hwnd, &items);
    on_command(hwnd, cmd);
}

fn on_command(hwnd: HWND, cmd: u32) {
    match cmd {
        0 => {}
        ID_SAVE => save_clip(),
        ID_OPEN => open_clips_folder(),
        ID_MIC => {
            with_app(|a| {
                a.cfg.mic = !a.cfg.mic;
                a.save_cfg();
                log!("mic {}", a.cfg.mic);
                a.rec.set_mic(a.cfg.mic);
            });
        }
        ID_PAUSE => {
            with_app(|a| {
                a.cfg.paused = !a.cfg.paused;
                a.save_cfg();
                log!("paused {}", a.cfg.paused);
                if a.cfg.paused {
                    // Paused means zero capture cost, not just "ignore the hotkey".
                    a.rec.stop();
                    a.error = None;
                    unsafe {
                        let _ = KillTimer(Some(a.hwnd), TIMER_RETRY);
                    }
                    a.refresh_tray();
                } else {
                    a.start_recording();
                }
            });
        }
        ID_AUTOSTART => {
            with_app(|a| {
                let want = !a.cfg.autostart;
                match autostart::apply(want) {
                    Ok(()) => {
                        a.cfg.autostart = want;
                        a.save_cfg();
                    }
                    Err(e) => log!("autostart {want} failed: {e}"),
                }
            });
        }
        ID_REMOVE => remove_quietclip(hwnd),
        ID_QUIT => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        c if (ID_LEN_BASE..ID_LEN_BASE + CLIP_LENGTHS.len() as u32).contains(&c) => {
            with_app(|a| {
                a.cfg.clip_seconds = CLIP_LENGTHS[(c - ID_LEN_BASE) as usize];
                a.save_cfg();
                log!("clip length {}s", a.cfg.clip_seconds);
                a.rec.resize(&a.cfg);
                a.refresh_tray();
            });
        }
        c if (ID_MON_BASE..ID_MON_BASE + 16).contains(&c) => {
            with_app(|a| {
                let m = c - ID_MON_BASE;
                if m != a.cfg.monitor {
                    a.cfg.monitor = m;
                    a.save_cfg();
                    log!("monitor {} selected", m + 1);
                    a.restart_recording();
                }
            });
        }
        _ => {}
    }
}

/// Snapshot the ring and write the MP4 on a background thread; the sound confirms it.
fn save_clip() {
    with_app(|a| {
        if a.cfg.paused {
            return;
        }
        let started = a.rec.save(&a.cfg, |result| match result {
            Ok(_) => sound::play_saved(),
            Err(e) => log!("save failed: {e}"),
        });
        if !started {
            log!("save ignored: one is already running");
        }
    });
}

/// Uninstall without an installer: confirm, remove the startup entry, delete settings and
/// logs (never clips), then quit. The user deletes the exe themselves.
fn remove_quietclip(hwnd: HWND) {
    let Some(clips) = with_app(|a| a.cfg.clips_dir()) else { return };
    let text = wide(&format!(
        "Remove QuietClip?

This removes it from startup and deletes its settings and logs:
  {}
  {}

Your clips are kept:
  {}

Afterwards you can delete quietclip.exe.",
        crate::util::config_dir().display(),
        crate::util::local_dir().display(),
        clips.display()
    ));
    let yes = unsafe { MessageBoxW(Some(hwnd), pcwstr(&text), w!("Remove QuietClip"), MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) } == IDYES;
    if !yes {
        return;
    }
    with_app(|a| {
        a.rec.stop();
        a.cfg.autostart = false; // nothing writes config after this point
    });
    let _ = autostart::apply(false);
    log!("removing QuietClip settings and logs");
    crate::util::log_close();
    let _ = std::fs::remove_dir_all(crate::util::config_dir());
    let _ = std::fs::remove_dir_all(crate::util::local_dir());
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

fn open_clips_folder() {
    let Some(dir) = with_app(|a| a.cfg.clips_dir()) else { return };
    let _ = std::fs::create_dir_all(&dir);
    let w = wide(&dir.to_string_lossy());
    unsafe {
        ShellExecuteW(None, w!("open"), pcwstr(&w), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let event = (lp.0 & 0xFFFF) as u32;
            if event == WM_CONTEXTMENU || event == NIN_SELECT || event == (NIN_SELECT | NINF_KEY) {
                show_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_HOTKEY if wp.0 as i32 == HOTKEY_SAVE => {
            if with_app(|_| ()).is_none() {
                log!("hotkey: app state busy, save skipped");
            }
            save_clip();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_RETRY => {
            with_app(|a| {
                unsafe {
                    let _ = KillTimer(Some(a.hwnd), TIMER_RETRY);
                }
                if !a.cfg.paused && !a.rec.is_running() {
                    a.start_recording();
                }
            });
            LRESULT(0)
        }
        WM_PIPELINE_FAILED => {
            let reason = FATAL_REASON.lock().ok().and_then(|mut r| r.take()).unwrap_or_else(|| "pipeline failed".into());
            with_app(|a| {
                if a.rec.is_running() {
                    log!("restarting capture: {reason}");
                    // Only a run that lasted a while earns a quick retry; a pipeline that keeps
                    // breaking right after starting backs off to every 30 s.
                    if a.started_at.elapsed() > std::time::Duration::from_secs(60) {
                        a.retry_attempt = 0;
                    }
                    a.rec.stop();
                    a.error = Some(reason);
                    a.refresh_tray();
                    a.schedule_retry();
                }
            });
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            // Debounce: one rebuild after the burst of mode/refresh/DPI changes settles.
            unsafe {
                SetTimer(Some(hwnd), TIMER_DISPLAY, DISPLAY_SETTLE_MS, None);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_DISPLAY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DISPLAY);
            }
            with_app(|a| {
                let want = gpu::resolve_monitor(a.cfg.monitor).map(|m| m.size);
                if a.rec.is_running() && want != Some(a.rec.src_size) {
                    log!("display changed: {:?} -> {:?}, rebuilding capture", a.rec.src_size, want);
                    a.restart_recording();
                } else if !a.cfg.paused && !a.rec.is_running() {
                    a.start_recording(); // a monitor may have come back
                } else {
                    log!("display changed: captured monitor unaffected");
                }
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            with_app(|a| {
                a.rec.stop();
                tray::remove(a.hwnd);
                unsafe {
                    let _ = UnregisterHotKey(Some(a.hwnd), HOTKEY_SAVE);
                    let _ = DestroyIcon(a.icon_on);
                    let _ = DestroyIcon(a.icon_paused);
                }
            });
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => {
            // Explorer restarted: the tray icon is gone and must be re-added.
            let readd = with_app(|a| {
                if a.msg_taskbar_created != 0 && msg == a.msg_taskbar_created {
                    tray::add(a.hwnd, a.icon(), &a.tip());
                    true
                } else {
                    false
                }
            });
            if readd == Some(true) {
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
    }
}

pub fn run() -> Result<()> {
    let cfg_path = Config::path();
    let cfg = Config::load(&cfg_path);
    log!(
        "start v{}: hotkey={} clip={}s mic={} paused={} autostart={} monitor={} {}fps max_h={} {}kbps {} out={}",
        env!("CARGO_PKG_VERSION"),
        cfg.hotkey, cfg.clip_seconds, cfg.mic, cfg.paused, cfg.autostart, cfg.monitor, cfg.fps,
        cfg.max_height, cfg.bitrate_kbps, cfg.codec, cfg.clips_dir().display()
    );

    if let Err(e) = autostart::apply(cfg.autostart) {
        log!("autostart sync failed: {e}");
    }

    unsafe {
        // WinRT (Windows.Graphics.Capture) on this UI thread.
        let _ = RoInitialize(RO_INIT_SINGLETHREADED);
        let hinstance = GetModuleHandleW(PCWSTR::null())?.into();
        let class = w!("QuietClipHidden");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinstance, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        // A real (never shown) top-level window: message-only windows can't own a popup menu.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), class, w!("QuietClip"), WS_OVERLAPPED,
            0, 0, 0, 0, None, None, Some(hinstance), None,
        )?;

        let hotkey_ok = match hotkey::parse(&cfg.hotkey) {
            Some((mods, vk)) => match RegisterHotKey(Some(hwnd), HOTKEY_SAVE, mods, vk) {
                Ok(()) => true,
                Err(e) => {
                    log!("hotkey {} taken by another app: {e}", cfg.hotkey);
                    false
                }
            },
            None => {
                log!("hotkey '{}' not understood", cfg.hotkey);
                false
            }
        };

        let cfg_clone = cfg.clone();
        let app = App {
            hwnd,
            cfg,
            cfg_path,
            icon_on: tray::make_icon(0xE5_3935),
            icon_paused: tray::make_icon(0x80_8080),
            hotkey_ok,
            msg_taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            rec: Recorder::new(&cfg_clone),
            error: None,
            retry_attempt: 0,
            started_at: std::time::Instant::now(),
        };
        tray::add(hwnd, app.icon(), &app.tip());
        APP.with(|a| *a.borrow_mut() = Some(app));
        with_app(|a| {
            if !a.cfg.paused {
                a.start_recording();
            }
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        APP.with(|a| a.borrow_mut().take());
    }
    log!("exit");
    Ok(())
}
