//! Notification-area icon: drawing the icon, add/update/remove, popup menu.

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyMenu, GetCursorPos, GetSystemMetrics,
    HICON, HMENU, ICONINFO, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MENU_ITEM_FLAGS,
    PostMessageW, SM_CXSMICON, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_NULL,
};
use windows::core::PCWSTR;

use crate::util::{pcwstr, wide};

pub const WM_TRAY: u32 = WM_APP + 1;
const TRAY_ID: u32 = 1;

/// Draw the tray glyph: a light ring with a filled center dot of `dot` (0xRRGGBB).
pub fn make_icon(dot: u32) -> HICON {
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as usize;
    let c = (size as f32 - 1.0) / 2.0;
    let r_outer = size as f32 / 2.0 - 0.5;
    let ring = (size as f32 / 10.0).max(1.4);
    let r_dot = r_outer * 0.45;
    let mut px = vec![0u32; size * size]; // BGRA, straight alpha
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            let cover = |edge: f32| (edge - d + 0.5).clamp(0.0, 1.0);
            let ring_a = cover(r_outer) * (1.0 - cover(r_outer - ring));
            let dot_a = cover(r_dot);
            let (rgb, a) = if dot_a > 0.0 {
                (dot, dot_a)
            } else {
                (0xF0F0F0, ring_a)
            };
            if a > 0.0 {
                px[y * size + x] = ((a * 255.0) as u32) << 24 | rgb;
            }
        }
    }
    unsafe {
        let color = CreateBitmap(size as i32, size as i32, 1, 32, Some(px.as_ptr() as *const _));
        let mask_bits = vec![0u8; size * size / 8 + size];
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, Some(mask_bits.as_ptr() as *const _));
        let info = ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: color, ..Default::default() };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        ..Default::default()
    }
}

fn set_tip(nid: &mut NOTIFYICONDATAW, tip: &str) {
    let w: Vec<u16> = tip.encode_utf16().take(nid.szTip.len() - 1).collect();
    nid.szTip[..w.len()].copy_from_slice(&w);
    nid.szTip[w.len()] = 0;
}

pub fn add(hwnd: HWND, icon: HICON, tip: &str) {
    let mut nid = data(hwnd);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = icon;
    set_tip(&mut nid, tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
}

pub fn update(hwnd: HWND, icon: HICON, tip: &str) {
    let mut nid = data(hwnd);
    nid.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    nid.hIcon = icon;
    set_tip(&mut nid, tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub fn remove(hwnd: HWND) {
    let nid = data(hwnd);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

// ---- menu ------------------------------------------------------------------

pub enum Item<'a> {
    Cmd { id: u32, label: &'a str, checked: bool },
    Sub { label: &'a str, items: Vec<Item<'a>> },
    Sep,
}

fn build(menu: HMENU, items: &[Item], keep: &mut Vec<Vec<u16>>) {
    for item in items {
        unsafe {
            match item {
                Item::Cmd { id, label, checked } => {
                    let w = wide(label);
                    let flags = MF_STRING | if *checked { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
                    let _ = AppendMenuW(menu, flags, *id as usize, pcwstr(&w));
                    keep.push(w);
                }
                Item::Sub { label, items } => {
                    let Ok(sub) = CreatePopupMenu() else { continue };
                    build(sub, items, keep);
                    let w = wide(label);
                    let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, pcwstr(&w));
                    keep.push(w);
                }
                Item::Sep => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
            }
        }
    }
}

/// Show the menu at the cursor and block until dismissed. Returns the chosen id (0 = none).
/// Callers must not hold app-state borrows across this: it runs a modal message loop.
pub fn popup(hwnd: HWND, items: &[Item]) -> u32 {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        let mut keep = Vec::new();
        build(menu, items, &mut keep);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when the user clicks elsewhere (KB135788).
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, Default::default(), Default::default());
        let _ = DestroyMenu(menu); // destroys submenus too
        cmd.0 as u32
    }
}
