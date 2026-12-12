# QuietClip

An always-on instant-replay recorder for Windows, built to cost as close to nothing as possible.
It keeps the last 30 s – 5 min of one monitor (plus system audio and your mic) in RAM. Press
**Alt+F9** and it saves that as an MP4. No UI beyond a tray icon, no editor, no uploads, no
network access at all.

- **GPU-only video path:** the screen is captured, converted and encoded on the GPU (NVENC HEVC).
  Frames never touch the CPU.
- **No encoding work for audio while you play:** sound is kept raw in RAM and encoded to AAC only
  when you save.
- **Static screens cost ~nothing:** capture only delivers frames when something changes.
- **Native and tiny:** a single ~0.5 MB exe written in Rust. No Electron, no WebView, no installer,
  no background updater.

## Requirements

- Windows 11 (24H2 or newer recommended)
- An NVIDIA GPU with NVENC HEVC support (GTX 10-series / Turing or newer) and a recent driver.
  AMD and Intel encoders are not supported yet.

## Install

1. Download `quietclip-<version>-x64.exe` from [Releases](https://github.com/alxwuz/quietclip/releases)
   and check its SHA-256 against `SHA256SUMS.txt` if you like.
2. Put it somewhere permanent (for example `%LOCALAPPDATA%\QuietClip\quietclip.exe`) and run it.
3. The exe is **not code-signed yet**, so Windows SmartScreen may say "Windows protected your PC".
   Click **More info → Run anyway**.

QuietClip adds itself to startup (per-user, no admin) and sits in the tray. That's it.

## Use

| | |
|---|---|
| **Save the last N seconds** | **Alt+F9** (a short sound confirms the save) |
| **Clips folder** | `%USERPROFILE%\Videos\QuietClip\YYYY-MM-DD_HH-MM-SS.mp4` |
| **Tray menu** | Save clip · Open clips folder · Record microphone · Clip length (30 s / 1 / 2 / 5 min) · Monitor · Pause · Start with Windows · Remove QuietClip… · Quit |
| **Pause** | Stops capture entirely (zero cost while paused) |

Each clip has HEVC video plus up to three AAC audio tracks:
**Mix** (system + mic, plays by default), **System audio** and **Microphone**, for editing.
With the microphone off, there's just System audio.

## Settings

`%APPDATA%\QuietClip\config.toml` (created on first run; edit it while QuietClip is closed).
See [`config.example.toml`](config.example.toml) for every option:

| Key | Default | |
|---|---|---|
| `hotkey` | `"Alt+F9"` | Modifiers Alt/Ctrl/Shift/Win; keys F1–F24, A–Z, 0–9, PrintScreen, Pause, … |
| `clip_seconds` | `60` | 30, 60, 120 or 300 |
| `mic` | `true` | Record the default microphone |
| `monitor` | `0` | 0 = primary; also selectable from the tray |
| `fps` | `30` | 30 or 60 (30 is the low-overhead default) |
| `max_height` | `1080` | 720, 1080 or 0 (native); scaled down on the GPU, never up |
| `bitrate_kbps` | `8000` | Video bitrate |
| `output_dir` | `""` | Empty = `Videos\QuietClip` |

Logs: `%LOCALAPPDATA%\QuietClip\quietclip.log`.

## Performance

Measured on a GTX 1650 SUPER at 1080p30, 8 Mbps HEVC:

| | |
|---|---|
| Game impact (Windows.Graphics.Capture, the normal path) | **About −4% average FPS and −12% 1% lows in a GPU-bound game** (164 → 158 fps in the benchmark). FFmpeg's own Windows.Graphics.Capture grabber with NVENC costs exactly the same (158 fps), so this is what capturing the screen 30 times a second costs on this GPU, not overhead QuietClip adds. |
| Game impact (DXGI fallback) | **About −14% FPS** (163 → 140 fps). This is the cost of Windows Desktop Duplication itself: FFmpeg's grabber costs the same, even at 1 fps. |
| CPU while recording | ~1% of one core on either capture path (worst case: full-screen 60 fps animation) |
| Idle CPU (tray only, paused) | 0 |
| Memory | ~200 MB private: an 80 MB video ring + 18 MB audio rings for 60 s, and ~100 MB used by the NVIDIA driver and encoder session |
| Saving a 60 s clip (3 audio tracks) | < 1 s |

### Benchmark

`bench\bench.ps1` runs a deterministic GPU load (`gpuload.exe`, a 1280×720 window rendering
fixed-cost frames uncapped) 10 times with QuietClip recording and 10 times on a baseline,
interleaved, and compares average FPS and 1% lows with Welch's t-test. The release gate uses
`-Reference <ffmpeg.exe>`: the baseline is FFmpeg capturing the same monitor the same way, so the
gate measures what QuietClip adds on top of the unavoidable cost of capture. QuietClip passes it on
Windows.Graphics.Capture. Results are in [`CHANGELOG.md`](CHANGELOG.md).

## How it works

```
Windows.Graphics.Capture (or DXGI Desktop Duplication fallback)
  → D3D11 video processor: BGRA → NV12, downscale (fixed-function, GPU)
  → NVENC HEVC (P1, no B-frames, IDR every 2 s)
  → RAM ring of encoded packets (whole GOPs evicted)
WASAPI loopback + mic → RAM rings of raw PCM with QPC timestamps
Alt+F9 → snapshot rings → AAC encode (Media Foundation) → faststart MP4 (no video re-encode)
```

If Windows.Graphics.Capture is unavailable (debloated Windows images often disable the
`CaptureService` it needs), QuietClip falls back to DXGI Desktop Duplication automatically.
It recovers on its own from GPU driver resets, resolution changes, monitor changes, the lock
screen and UAC prompts, and audio device switches. The full design is in [`SPEC.md`](SPEC.md).

## Known limits

- **If Windows.Graphics.Capture is unavailable, the fallback costs about 14% FPS in GPU-heavy games.**
  Debloated Windows images often disable the `CaptureService` it needs; the tray tooltip tells you
  when QuietClip is on the fallback. To re-enable the service, run this in an admin PowerShell, then
  sign out and back in (locking the screen is not enough):
  `sc.exe config CaptureService start= demand`
  Editing the service's `Start` value in the registry is not enough on its own: Windows only reads
  it at boot or sign-in, and the per-user copy of the service made at your current sign-in stays
  disabled until then.
- SDR only: with Windows HDR on, colors may look washed out (the tray tooltip says so).
- Old games using true exclusive fullscreen can bypass the desktop compositor and capture black.
- DRM-protected video (some players and browsers) captures as black.
- Nothing is captured while the display is off.
- One monitor at a time.

## Privacy

QuietClip never connects to the network. Recordings stay in RAM until you press the hotkey, and
saved clips go only to your clips folder.

## Uninstall

Tray menu → **Remove QuietClip…** removes the startup entry and its settings and logs (never your
clips), then quits. Delete the exe afterwards.

## Build from source

Rust (stable, MSVC toolchain) on Windows:

```
cargo build --release
target\release\quietclip.exe --capture-test 10 test.hevc   # developer check of the video path
cargo test --release
```

## License

QuietClip is **free for noncommercial use** under the
[PolyForm Noncommercial License 1.0.0](LICENSE.md): personal, hobby, research, education and
non-profit use are all fine. **Commercial use needs a separate license from the author.** Please
[open an issue](https://github.com/alxwuz/quietclip/issues) to ask. Third-party components keep
their own licenses ([`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md)).
