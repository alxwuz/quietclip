//! Parse "Alt+F9"-style strings into RegisterHotKey arguments.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};

pub fn parse(s: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = MOD_NOREPEAT;
    let mut vk = None;
    for part in s.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "alt" => mods |= MOD_ALT,
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "shift" => mods |= MOD_SHIFT,
            "win" => mods |= MOD_WIN,
            key => {
                if vk.is_some() {
                    return None; // two non-modifier keys
                }
                vk = Some(key_code(key)?);
            }
        }
    }
    vk.map(|v| (mods, v))
}

fn key_code(key: &str) -> Option<u32> {
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then_some(0x70 + n - 1); // VK_F1..VK_F24
    }
    let b = key.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_alphanumeric()) {
        return Some(b[0].to_ascii_uppercase() as u32); // 'A'..'Z', '0'..'9'
    }
    Some(match key {
        "printscreen" | "prtsc" => 0x2C,
        "pause" => 0x13,
        "scrolllock" => 0x91,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_hotkeys() {
        assert_eq!(parse("Alt+F9"), Some((MOD_NOREPEAT | MOD_ALT, 0x78)));
        assert_eq!(parse("ctrl + shift + s"), Some((MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT, b'S' as u32)));
        assert_eq!(parse("F24"), Some((MOD_NOREPEAT, 0x87)));
        assert_eq!(parse("Alt+F25"), None);
        assert_eq!(parse("Alt+A+B"), None);
        assert_eq!(parse("Alt"), None);
    }
}
