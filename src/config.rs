//! `%APPDATA%\QuietClip\config.toml`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::log;
use crate::util;

pub const CLIP_LENGTHS: [u32; 4] = [30, 60, 120, 300];

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// Save hotkey, e.g. "Alt+F9", "Ctrl+Shift+S".
    pub hotkey: String,
    /// Replay length in seconds (30, 60, 120 or 300).
    pub clip_seconds: u32,
    /// Record the default microphone.
    pub mic: bool,
    /// Recording paused (hotkey does nothing).
    pub paused: bool,
    /// Start with Windows (HKCU Run key).
    pub autostart: bool,
    /// Clip folder. Empty = %USERPROFILE%\Videos\QuietClip.
    pub output_dir: String,
    /// Monitor index. 0 = primary.
    pub monitor: u32,
    /// Capture rate: 30 or 60.
    pub fps: u32,
    /// Output height cap (scaled down on the GPU, never up): 720 or 1080. 0 = native.
    pub max_height: u32,
    /// Video target bitrate in kbit/s.
    pub bitrate_kbps: u32,
    /// "hevc" or "h264".
    pub codec: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: "Alt+F9".into(),
            clip_seconds: 60,
            mic: true,
            paused: false,
            autostart: true,
            output_dir: String::new(),
            monitor: 0,
            fps: 30,
            max_height: 1080,
            bitrate_kbps: 8000,
            codec: "hevc".into(),
        }
    }
}

const HEADER: &str = "# QuietClip settings. Edit while QuietClip is closed; the tray menu rewrites this file.\n\
# See config.example.toml in the repo for every option.\n\n";

impl Config {
    pub fn path() -> PathBuf {
        util::config_dir().join("config.toml")
    }

    /// Load from disk. A missing file is created with defaults; an unparsable file is
    /// moved aside to `config.toml.bad` and replaced with defaults.
    pub fn load(path: &Path) -> Self {
        let cfg = match fs::read_to_string(path) {
            Ok(text) => match toml::from_str::<Config>(&text) {
                Ok(c) => c,
                Err(e) => {
                    log!("config parse error, using defaults: {e}");
                    let _ = fs::rename(path, path.with_extension("toml.bad"));
                    Config::default()
                }
            },
            Err(_) => Config::default(),
        };
        let cfg = cfg.sanitized();
        if !path.exists() {
            cfg.save(path);
        }
        cfg
    }

    fn sanitized(mut self) -> Self {
        if !CLIP_LENGTHS.contains(&self.clip_seconds) {
            self.clip_seconds = 60;
        }
        if self.fps != 30 && self.fps != 60 {
            self.fps = 30;
        }
        if ![0, 720, 1080].contains(&self.max_height) {
            self.max_height = 1080;
        }
        self.bitrate_kbps = self.bitrate_kbps.clamp(1000, 50_000);
        if self.codec != "hevc" && self.codec != "h264" {
            self.codec = "hevc".into();
        }
        self
    }

    /// Atomic write (tmp + rename).
    pub fn save(&self, path: &Path) {
        let Ok(body) = toml::to_string_pretty(self) else { return };
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("toml.tmp");
        if fs::write(&tmp, format!("{HEADER}{body}")).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }

    pub fn clips_dir(&self) -> PathBuf {
        if self.output_dir.trim().is_empty() {
            util::default_clips_dir()
        } else {
            PathBuf::from(self.output_dir.trim())
        }
    }
}
