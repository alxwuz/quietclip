# QuietClip — v1 Spec

An always-on, tray-only instant-replay recorder for Windows. Press a hotkey and it saves the last N seconds of one monitor, with system and mic audio, as an MP4.

**Prime directive: lowest resource usage wins.** When quality, features, or convenience conflict with CPU, GPU, RAM, disk, or frame-time cost, choose the cheaper option and make the expensive one an opt-in setting.

---

## 1. Decisions (from the design grilling)

| # | Topic | Decision |
|---|---|---|
| 1 | Product | Always-on replay buffer that saves the last N seconds on a hotkey |
| 2 | GPU support | **NVIDIA NVENC only in v1**, behind an `Encoder` trait (AMF in v2, QSV after) |
| 3 | Language | **Rust** (`windows` crate + bindgen bindings for `nvEncodeAPI.h`) |
| 4 | Buffer location | **RAM ring buffer**, allocated once when the clip length is set; no disk I/O during play |
| 5 | When recording | **Always on**, including the desktop. Win11 24H2+ WGC skips static frames, so an idle desktop costs ~nothing |
| 6 | Capture target | **One chosen monitor** (default: primary), set from the tray |
| 7 | Audio | System loopback + **mic on by default**. Stored as raw PCM, encoded to AAC only on save. 3 tracks: mix / system / mic |
| 8 | UI | **Tray icon + menu only.** No editor, no gallery. A **sound** confirms each save |
| 9 | Overhead bar | Impact on FPS and 1% lows is **indistinguishable from noise** (10 vs 10 runs, 95% CIs overlap) **and the mean difference is ≤ 0.5%** |
| 10 | Lifetime | Starts with Windows (HKCU Run key), single instance, fails quietly, **no auto-updater** |
| 11 | HDR | **SDR 8-bit capture only.** On an HDR monitor the tray shows "HDR on, colors may look off". Tone-mapping later, opt-in |

## 2. Defaults

| Setting | Default | Options |
|---|---|---|
| Capture rate | **30 fps** (`MinUpdateInterval` = 33.3 ms) | 60 |
| Output resolution | **1080p** (scaled down on the GPU if the monitor is larger, never scaled up) | 720p, native |
| Codec | **HEVC**, NVENC preset **P1**, single pass, no lookahead, **no B-frames** | H.264 |
| Rate control | VBR, **8 Mbps** target, 10 Mbps max, VBV = 1 s | |
| Keyframes | Forced IDR every **2 s of wall time** | |
| Clip length | **60 s** | 30 s / 2 min / 5 min |
| Audio | System stereo + mic mono, 48 kHz s16 PCM in RAM → AAC-LC 160 kbps on save | mic toggle |
| Hotkey | **Alt+F9** | `config.toml` |
| Output | `%USERPROFILE%\Videos\QuietClip\YYYY-MM-DD_HH-MM-SS.mp4` | `config.toml` |
| Priority | Process `BELOW_NORMAL_PRIORITY_CLASS`; D3D device `SetGPUThreadPriority(-7)` | |

**RAM budget at the 60 s default:** video ≈ 60 MB (8 Mbps × 60 s) + 25% headroom = 75 MB; system PCM 11.5 MB; mic PCM 5.8 MB → **≈ 92 MB buffer**. At 5 min: ≈ 460 MB.

## 3. Budgets (the acceptance gate)

| Metric | Budget |
|---|---|
| Avg FPS and 1% lows | Not statistically distinguishable from baseline (10 vs 10 runs); mean difference ≤ 0.5% |
| CPU while recording | < 1% of one core, averaged |
| Process memory (excluding the ring buffer) | < 30 MB |
| Binary | < 5 MB, single exe, no runtime or installer |
| Save latency (60 s clip) | < 1 s from hotkey to file closed |
| Idle desktop (static screen) | ~0 encoded frames/s, CPU ≈ 0% |

## 4. Architecture

```
 WGC FrameArrived (free-threaded pool, 2 buffers, BGRA8)
        │  GPU only
        ▼
 ID3D11VideoProcessor  ── BGRA→NV12 + downscale (fixed-function)
        │  NV12 texture from a pool of 4, pre-registered with NVENC
        ▼
 NVENC (async mode, completion events)
        │  HEVC packets
        ▼
 Video ring buffer (preallocated bytes + index: offset,len,pts,is_idr)

 WASAPI loopback (event-driven) ──► System PCM ring (preallocated)
 WASAPI mic capture (event-driven) ─► Mic PCM ring (preallocated)

 Hotkey (RegisterHotKey) ─► Save thread:
      snapshot the index window → copy bytes out → AAC-encode PCM (MF AAC MFT)
      → mix track → mux MP4 (no video re-encode) → PlaySound
```

### Threads
- **Main:** Win32 message loop (tray, hotkey, `WM_DISPLAYCHANGE`). Sleeps when there are no messages.
- **Capture/encode submit:** runs on WGC `FrameArrived` callbacks. Does the video-processor blit and `nvEncEncodePicture`.
- **Encode output:** waits on NVENC completion events, locks the bitstream, and appends to the video ring.
- **Audio ×2:** event-driven WASAPI capture into the PCM rings.
- **Save:** spawned on demand, then exits.

### Timing
- Every stream is stamped with **QPC** (`QueryPerformanceCounter`). Clips are cut and A/V is aligned by QPC.
- **Variable frame rate:** static frames that WGC skips produce no packets. The MP4 stores per-sample durations, so frames are never duplicated.
- **Cutting a clip:** start at the latest IDR ≤ `now − length` (the clip may run up to 2 s long). Because a static screen can go a long time without frames, the index always keeps the most recent IDR, even when it falls outside the window.

### Ring buffer
- A byte ring sized at `bitrate_max × length × 1.25`, plus a fixed-capacity index.
- **Eviction:** drop the oldest packets once they're older than `length + 2 s` or the space is needed. Always evict whole GOPs, IDR to IDR.
- **Saving:** take the lock, copy the index range, release the lock, then `memcpy` the bytes (≈ 60 MB at about 10 ms). Capture never waits on file I/O.

### Muxing
- MP4 with `hvc1` video, three AAC tracks (track 1 = mix, default; 2 = system; 3 = mic), and per-sample durations.
- Muxer: evaluate the `mp4` crate's HEVC support; if it falls short, hand-roll a minimal non-fragmented writer (`ftyp`/`mdat`/`moov`). Prefer the hand-rolled writer if the crate pulls in heavy dependencies.

### Failure handling (fail quiet)
- Device removed or reset, NVENC error, monitor unplugged, or a secure desktop (UAC/lock screen): tear down, retry with backoff (1 s, 2 s, 5 s, 10 s, then every 30 s), and show the state on the tray icon (tooltip and icon variant). **No modal dialogs, ever.**
- Monitor resolution or refresh rate changes: rebuild the capture, video processor and encoder, and keep the ring. Clips that span the change are cut at the change point.
- Single instance enforced with the named mutex `Local\QuietClip`.

## 5. Dependencies (keep minimal)
- `windows` (Win32 + WinRT: Graphics.Capture, D3D11, DXGI, WASAPI, Media Foundation AAC, Shell_NotifyIcon, RegisterHotKey, PlaySound)
- `bindgen` (build-time) for `nvEncodeAPI.h`; load `nvEncodeAPI64.dll` at runtime (no link-time dependency on NVIDIA)
- `serde` + `toml` for config
- No async runtime, no GUI framework, no tray crate, no logging framework beyond a small rolling file log

Release profile: `opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`.

## 6. Repository layout
```
quietclip/
  Cargo.toml
  build.rs                 # bindgen for NVENC header
  config.example.toml
  assets/save.wav          # embedded via include_bytes!
  src/
    main.rs                # single-instance, message loop, wiring
    tray.rs                # Shell_NotifyIcon + menu
    hotkey.rs
    config.rs
    capture/wgc.rs         # monitor capture session, MinUpdateInterval
    gpu/convert.rs         # ID3D11VideoProcessor BGRA→NV12 + scale
    encode/mod.rs          # Encoder trait
    encode/nvenc.rs
    audio/wasapi.rs        # loopback + mic, event-driven
    ring/video.rs
    ring/pcm.rs
    save/mod.rs            # snapshot → AAC → mix → mux
    save/mp4.rs
    autostart.rs           # HKCU Run key
  bench/
    bench.ps1              # PresentMon runs, 10 vs 10, Welch t-test, CSV + verdict
```

## 7. Milestones
1. **M0 Skeleton:** tray, hotkey, config, single instance, autostart, save sound. Usage at idle measured. ✅ 2026-12-09: 374 KB exe, 0.0 ms CPU over 60 s idle, 2.4 MB private memory.
2. **M1 Video path:** WGC → video processor → NVENC → write a raw `.hevc` stream to disk for verification. Confirm the CPU budget.
3. **M2 Replay:** video ring buffer + MP4 mux on hotkey. Clips play in Windows Media Player, VLC, Discord.
4. **M3 Audio:** WASAPI loopback + mic → PCM rings → AAC on save, 3 tracks, A/V sync within one frame.
5. **M4 Hardening:** device loss, display changes, secure desktop, monitor selection, HDR detection notice.
6. **M5 Gate:** `bench/bench.ps1` passes on 2 games. Every later change must keep passing it.

## 8. Requirements and risks
- **OS:** Windows 11 required (WGC `IsBorderRequired`). **24H2+ recommended**: `MinUpdateInterval` and static-frame skipping exist only there. On older builds, extra frames are dropped in the callback; the capture copy still costs something, but encoding is skipped.
- **Exclusive fullscreen:** older true-exclusive-fullscreen titles can bypass DWM, so monitor capture may see black or stale frames. Most modern games use flip model or fullscreen optimizations and are fine. Document it; don't fight it in v1.
- **DRM content** (some video players and browsers) captures as black. Expected.
- **MinUpdateInterval** is poorly documented; values below 1 ms misbehave. We use 16.6 or 33.3 ms only.
- **NVENC D3D11 input:** register NV12 textures with the matching `NV_ENC_BUFFER_FORMAT_NV12`; a format mismatch fails registration.
- **EcoQoS / power throttling:** might lower CPU further but risks capture jitter on E-cores. Benchmark it in M5 before turning it on.

## 9. Out of scope for v1
AMD/Intel encoders, HDR/tone-mapping, multi-monitor, per-game capture, disk-backed buffer, editor/gallery, uploads, auto-update, settings window.

## References
- LTT Labs, recorder frame-cost study (Aug 2026): https://www.lttlabs.com/articles/2026/08/24/your-screen-recorder-wants-to-steal-your-frames
- WGC static-frame skip on 24H2 (WebRTC): https://webrtc.googlesource.com/src/+/HEAD/modules/desktop_capture/win/wgc_capture_session.cc
- MinUpdateInterval usage (OBS): https://obs-versions.com/community/pulls/12759 and https://github.com/robmikh/Win32CaptureSample/issues/82
- NVENC programming guide: https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-video-encoder-api-prog-guide/index.html
- D3D11 → NVENC reference (Sunshine): https://docs.lizardbyte.dev/projects/sunshine/master/classplatf_1_1dxgi_1_1d3d__nvenc__encode__device__t.html
- WASAPI loopback / process loopback sample: https://learn.microsoft.com/en-us/samples/microsoft/windows-classic-samples/applicationloopbackaudio-sample/
- `windows-capture` crate (reference only): https://docs.rs/crate/windows-capture/2.0.0
