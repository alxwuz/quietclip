# Changelog

## 0.1.0 — 2026-12-11

First public release.

### Features
- Always-on replay buffer of one monitor in RAM (30 s / 1 / 2 / 5 min), saved as MP4 with
  **Alt+F9**; a short sound confirms each save.
- GPU-only video: Windows.Graphics.Capture (with an automatic DXGI Desktop Duplication fallback for
  debloated Windows images), D3D11 video-processor conversion, NVENC HEVC. 1080p30, 8 Mbps by
  default.
- Audio: system loopback + microphone, kept raw in RAM and encoded to AAC only when saving.
  Three tracks: Mix (default), System audio, Microphone.
- Faststart MP4 (`hvc1`), so clips start playing immediately in browsers and Discord.
- Static screens cost almost nothing (no new frames are captured) yet still save a clip: the last
  frame is re-encoded as a keyframe every 2 s while nothing changes.
- Tray-only UI: save, open folder, mic toggle, clip length, monitor, pause, start with Windows,
  remove.
- Hardening: rebuilds itself after GPU driver resets, resolution and monitor changes; resumes
  within ~1 s after the lock screen or UAC prompts; follows default audio device changes.
- Uninstall from the tray ("Remove QuietClip…"); no installer.

### Measured (GTX 1650 SUPER, 1080p30 HEVC 8 Mbps, DXGI fallback)
- CPU while recording: ~1.1–1.5% of one core; 0 while paused.
- Saving a 60 s clip with three audio tracks: 834 ms.
- A/V sync: mean offset 0.7 ms over 25 flash/beep pairs, no drift.
- Benchmark gate (`bench\bench.ps1`): **result withdrawn, re-measurement pending.** The gate
  runs published with this release were invalid: the display was asleep during them, so desktop
  duplication delivered no frames and QuietClip captured nothing in the "on" runs. The script now
  refuses to count an "on" run unless QuietClip actually captured frames. The earlier
  measurements above (CPU, save time, A/V sync) were taken with capture working.

### Known limits
- NVIDIA GPUs only (NVENC); AMD/Intel encoders are planned.
- SDR only; colors may look off with Windows HDR enabled.
- Memory is ~200 MB private (ring buffers ~100 MB for 60 s, plus ~100 MB of NVIDIA driver and
  encoder-session overhead), above the original 30 MB non-ring target.
- The exe is not code-signed yet; SmartScreen will warn on first run.
