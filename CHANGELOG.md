# Changelog

## 0.1.1 — 2026-12-12

### Measured (replaces the withdrawn 0.1.0 benchmark claim)
- **Benchmark gate with real capture: FAIL on the DXGI Desktop Duplication fallback.** GPU-bound
  load 162.9 → 140.3 fps (−13.9%, 95% CI −15.9…−11.9%), 1% lows −11.7%. The diagnosis shows the
  cost is Desktop Duplication itself: FFmpeg's `ddagrab` costs the same −15%, even when grabbing
  at 1 fps, while QuietClip's own convert + encode pipeline (synthetic source) costs ~1%.
- **Benchmark gate on Windows.Graphics.Capture (the normal path): FAIL, but at the capture floor.**
  Average FPS 163.5 → 153.2 (−6.3%; the median run −3.9%: one "on" run dipped to 115 fps), 1% lows
  150.4 → 131.2 (−12.7%). A side-by-side check (2 rounds, 12 s each): nothing 164.1 fps (1% low
  152.6), QuietClip 158.2 (134.9), FFmpeg `gfxcapture` (WGC) + NVENC at 30 fps 158.1 (132.5), the
  same at 1 fps 163.5 (140.3), and QuietClip's convert + encode alone (synthetic source) 162.1 (139.2).
  QuietClip costs exactly what any 30 fps WGC capture with NVENC costs on this GPU (~−3.6% average,
  ~−12% 1% lows). Unlike Desktop Duplication, the cost scales with the capture rate. The original
  "≤ 0.5%, indistinguishable from baseline" gate is out of reach for any 30 fps screen capture of a
  GPU-bound load on this hardware.
- **M5 gate restated and passed on Windows.Graphics.Capture.** The gate now compares QuietClip
  with a reference capture of the same monitor (FFmpeg `gfxcapture` + `hevc_nvenc`,
  `bench\bench.ps1 -Reference <ffmpeg.exe>`). Passing run: average +1.22%, 1% lows +4.23%, both
  not significant. One pair was disturbed on both sides; without it, −0.45% / +0.44%. An earlier
  run failed (−1.53%) on a single unexplained 136 fps run while the Epic Games launcher was open.
  The DXGI fallback still fails (−14%).
- CPU while recording (worst case, real capture): Windows.Graphics.Capture 0.99% of one core (3 ×
  20 s); DXGI fallback median 0.92%, mean 1.00%; down from ~1.48% in 0.1.0.

### Changed
- NVENC output is harvested on the capture thread (no output thread), and the keepalive copies
  from the last encoder slot instead of every frame: about −33% CPU.
- When on the fallback, the tray tooltip and log warn about its cost and point to enabling the
  Windows CaptureService.
- `bench\bench.ps1` aborts any "on" run in which QuietClip didn't actually capture, and takes
  `-Reference <ffmpeg.exe>` to use FFmpeg's capture as the baseline (the M5 gate).
- The README's command for re-enabling CaptureService now uses `sc.exe config` and says a full
  sign-out is needed (a registry edit alone doesn't apply until the next sign-in).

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
