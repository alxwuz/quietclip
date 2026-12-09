//! The "clip saved" blip: a short two-tone WAV synthesized once and played from memory.

use std::sync::OnceLock;

use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

const RATE: u32 = 48_000;

fn tone(out: &mut Vec<i16>, hz: f32, ms: u32, amp: f32) {
    let n = RATE * ms / 1000;
    let fade = (RATE * 6 / 1000) as f32; // 6 ms attack/release, avoids clicks
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        let env = (i as f32 / fade).min(1.0).min((n - i) as f32 / fade);
        let s = (t * hz * std::f32::consts::TAU).sin() * amp * env;
        out.push((s * i16::MAX as f32) as i16);
    }
}

fn wav() -> &'static [u8] {
    static WAV: OnceLock<Vec<u8>> = OnceLock::new();
    WAV.get_or_init(|| {
        let mut pcm = Vec::new();
        tone(&mut pcm, 880.0, 55, 0.22);
        tone(&mut pcm, 1320.0, 75, 0.22);
        let data_len = (pcm.len() * 2) as u32;
        let mut v = Vec::with_capacity(44 + data_len as usize);
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVEfmt ");
        v.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
        v.extend_from_slice(&1u16.to_le_bytes()); // PCM
        v.extend_from_slice(&1u16.to_le_bytes()); // mono
        v.extend_from_slice(&RATE.to_le_bytes());
        v.extend_from_slice(&(RATE * 2).to_le_bytes()); // byte rate
        v.extend_from_slice(&2u16.to_le_bytes()); // block align
        v.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        for s in pcm {
            v.extend_from_slice(&s.to_le_bytes());
        }
        v
    })
}

/// Fire-and-forget; returns immediately.
pub fn play_saved() {
    unsafe {
        let _ = PlaySoundW(
            PCWSTR(wav().as_ptr() as *const u16),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}
