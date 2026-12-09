//! Hidden window, message loop and tray/hotkey command handling.

use std::cell::RefCell;
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::Shell::{NIN_SELECT, NINF_KEY, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, GetMessageW,
    HICON, MSG, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SW_SHOWNORMAL,
    WINDOW_EX_STYLE, WM_CONTEXTMENU, WM_DESTROY, WM_HOTKEY, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{PCWSTR, Result, w};

use crate::config::{CLIP_LENGTHS, Config};
use crate::tray::{self, Item, WM_TRAY};
use crate::util::{pcwstr, wide};
use crate::{autostart, hotkey, log, sound};

const HOTKEY_SAVE: i32 = 1;

const ID_SAVE: u32 = 100;
const ID_OPEN: u32 = 101;
const ID_MIC: u32 = 102;
const ID_PAUSE: u32 = 103;
const ID_AUTOSTART: u32 = 104;
const ID_QUIT: u32 = 105;
const ID_LEN_BASE: u32 = 200; // + index into CLIP_LENGTHS

struct App {
    hwnd: HWND,
    cfg: Config,
    cfg_path: PathBuf,
    icon_on: HICON,
    icon_paused: HICON,
    hotkey_ok: bool,
    msg_taskbar_created: u32,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

impl App {
    fn icon(&self) -> HICON {
        if self.cfg.paused { self.icon_paused } else { self.icon_on }
    }

    fn tip(&self) -> String {
        let state = if self.cfg.paused { "paused" } else { "not recording yet (M0)" };
        let hk = if self.hotkey_ok {
            self.cfg.hotkey.clone()
        } else {
            format!("{} unavailable", self.cfg.hotkey)
        };
        format!("QuietClip — {state}\nSave: {hk}")
    }

    fn refresh_tray(&self) {
        tray::update(self.hwnd, self.icon(), &self.tip());
    }

    fn save_cfg(&self) {
        self.cfg.save(&self.cfg_path);
    }
}

fn len_label(s: u32) -> String {
    if s < 60 { format!("{s} seconds") } else { format!("{} min", s / 60) }
}

fn show_menu(hwnd: HWND) {
    // Snapshot state, then release the borrow before the modal menu loop.
    let Some(cfg) = with_app(|a| a.cfg.clone()) else { return };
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
        Item::Cmd { id: ID_PAUSE, label: "Pause", checked: cfg.paused },
        Item::Cmd { id: ID_AUTOSTART, label: "Start with Windows", checked: cfg.autostart },
        Item::Sep,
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
            });
        }
        ID_PAUSE => {
            with_app(|a| {
                a.cfg.paused = !a.cfg.paused;
                a.save_cfg();
                a.refresh_tray();
                log!("paused {}", a.cfg.paused);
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
        ID_QUIT => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        c if (ID_LEN_BASE..ID_LEN_BASE + CLIP_LENGTHS.len() as u32).contains(&c) => {
            with_app(|a| {
                a.cfg.clip_seconds = CLIP_LENGTHS[(c - ID_LEN_BASE) as usize];
                a.save_cfg();
                log!("clip length {}s", a.cfg.clip_seconds);
            });
        }
        _ => {}
    }
}

/// M0: no capture pipeline yet. Confirms the hotkey path end to end with the save sound.
fn save_clip() {
    let Some(paused) = with_app(|a| a.cfg.paused) else { return };
    if paused {
        return;
    }
    log!("save requested (no recorder yet)");
    sound::play_saved();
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
            save_clip();
            LRESULT(0)
        }
        WM_DESTROY => {
            with_app(|a| {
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
        "start: hotkey={} clip={}s mic={} paused={} autostart={} monitor={} {}fps max_h={} {}kbps {} out={}",
        cfg.hotkey, cfg.clip_seconds, cfg.mic, cfg.paused, cfg.autostart, cfg.monitor, cfg.fps,
        cfg.max_height, cfg.bitrate_kbps, cfg.codec, cfg.clips_dir().display()
    );

    if let Err(e) = autostart::apply(cfg.autostart) {
        log!("autostart sync failed: {e}");
    }

    unsafe {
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

        let app = App {
            hwnd,
            cfg,
            cfg_path,
            icon_on: tray::make_icon(0xE5_3935),
            icon_paused: tray::make_icon(0x80_8080),
            hotkey_ok,
            msg_taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
        };
        tray::add(hwnd, app.icon(), &app.tip());
        APP.with(|a| *a.borrow_mut() = Some(app));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        APP.with(|a| a.borrow_mut().take());
    }
    log!("exit");
    Ok(())
}
