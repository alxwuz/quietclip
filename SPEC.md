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

| Metric | Budget | Status (GTX 1650 SUPER) |
|---|---|---|
| Avg FPS and 1% lows | Not significantly worse than a reference capture of the same monitor (FFmpeg `gfxcapture` WGC 30 fps + `hevc_nvenc` P1 8 Mbps), 10 vs 10 runs; mean drop ≤ 0.5%. (Restated in M5: the original "indistinguishable from no capture" is out of reach for any 30 fps capture of a GPU-bound load.) | ✅ WGC: passes against the reference. Absolute cost of capture on this GPU: ~−3.6% average, ~−12% 1% lows vs nothing running. DXGI fallback: −14%, fails. See M5. |
| CPU while recording | < 1% of one core, averaged | ⚠️ 0.1.0: 1.07% calm desktop, 1.46% worst case (DXGI fallback, full-screen animation). After 0.1.0, harvesting NVENC output on the capture thread (no output thread) and dropping the per-frame keepalive copy cut the synthetic-source cost from 1.000% to 0.837% (4 runs each, sd ≈ 0.02); **real capture** (DXGI fallback, worst case: full-screen 60 fps animation, 6 × 20 s): median 0.92%, mean 1.00% of one core (runs 0.900, 0.906, 0.920, 0.927, 1.094, 1.225%), down from ~1.48% in 0.1.0 (−33%). Median meets the < 1% budget; the mean sits at the limit, so the worst case is borderline. **WGC** (same worst case, 3 × 20 s): 0.968, 0.999, 1.001%, mean 0.99%, also at the limit. |
| QuietClip's own memory (excluding rings and the GPU driver) | < 30 MB | ✅ ~2 MB |
| GPU driver + encoder session (outside our control) | — (recorded, not budgeted) | ~105 MB private / ~41 MB working set: D3D11 device +48 MB, NVENC session +57 MB (logged at pipeline start) |
| Binary | < 5 MB, single exe, no runtime or installer | ✅ ~0.6 MB |
| Save latency (60 s clip) | < 1 s from hotkey to file closed | ✅ 834 ms with 3 audio tracks |
| Idle desktop (static screen) | ~0 encoded frames/s, CPU ≈ 0% | ✅ capture blocks until the screen changes; 0 ms CPU while paused |

The original row "process memory < 30 MB excluding the ring" was restated after M5 measured that the NVIDIA driver alone commits ~105 MB for any D3D11 device plus NVENC session; QuietClip's own allocations are what this project controls.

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
- **Capture/encode submit:** runs on WGC `FrameArrived` callbacks (or the DXGI duplication thread when falling back). Does the video-processor blit and `nvEncEncodePicture`.

### Capture backends
- **Windows.Graphics.Capture** is primary.
- **DXGI Desktop Duplication** is the automatic fallback when WGC can't start. Debloated Windows images often disable the `CaptureService` that WGC depends on (error `0x80070422`). The fallback asks for 8-bit BGRA (`DuplicateOutput1`), blocks in `AcquireNextFrame` so a static screen costs nothing, paces itself at the configured fps, skips pointer-only updates, and re-duplicates with backoff after `ACCESS_LOST`.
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
- NVENC: hand-written FFI for the subset we use (`src/encode/nvenc_sys.rs`), translated from the vendored `vendor/nvEncodeAPI.h` (API 13.0, MIT). Compile-time `size_of`/`offset_of` assertions match MSVC's layout of the same header. `nvEncodeAPI64.dll` is loaded at runtime (no link-time dependency on NVIDIA, no bindgen/libclang)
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
    capture.rs             # WGC (MinUpdateInterval) + DXGI duplication fallback + synthetic test source
    gpu.rs                 # adapter/monitor selection, ID3D11VideoProcessor BGRA→NV12 + scale
    pipeline.rs            # capture → convert → encode wiring, IDR cadence, stats
    captest.rs             # --capture-test developer check
    encode/mod.rs          # Encoder trait
    encode/nvenc.rs
    encode/nvenc_sys.rs    # NVENC FFI with layout assertions
  vendor/nvEncodeAPI.h     # NVENC API 13.0 header (MIT), source of nvenc_sys.rs
    ring.rs                # video packet ring (GOP-aligned eviction, snapshot)
    recorder.rs            # pipeline → ring; save thread; clip retiming
    mp4.rs                 # faststart MP4 writer: hvc1 + AAC tracks, interleaved; SPS parsing for hvcC
    audio.rs               # WASAPI capture, PCM window render + mix, Media Foundation AAC
    autostart.rs           # HKCU Run key
  bench/
    bench.ps1              # PresentMon runs, 10 vs 10, Welch t-test, CSV + verdict
```

## 7. Milestones
1. **M0 Skeleton:** tray, hotkey, config, single instance, autostart, save sound. Usage at idle measured. ✅ 2026-12-09: 374 KB exe, 0.0 ms CPU over 60 s idle, 2.4 MB private memory.
2. **M1 Video path:** WGC → video processor → NVENC → write a raw `.hevc` stream to disk for verification. Confirm the CPU budget. 🟡 2026-12-11 (works; CPU budget not met in the worst case) (`quietclip.exe --capture-test [--synthetic] [secs] [out.hevc]`). On a GTX 1650 SUPER, 1080p30 HEVC 8 Mbps, real capture through the DXGI fallback (WGC is blocked on the dev machine) of a constantly changing desktop: 618 frames in 21 s, 0 drops, 0 decode errors, HEVC Main, BT.709 limited range, an IDR every 2 s, no B-frames. **Process CPU, cycle-exact:** 1.06–1.09% of one core on a calm desktop (29.4 fps), and **1.46–1.51% in the worst case**: a 60 fps animation captured at a full 30.1 fps, 631/631 frames, 0 drops. Per frame: capture thread ≈ 1.42M cycles (duplication acquire/release + blit + NVENC submit), encoder output thread ≈ 0.31M. Under heavy compositor load the driver calls slow down (blit call 8 → 142 µs), spinning on GPU synchronization. NVENC load 8–11%. Desktop Duplication delivers nothing while the display is off.

**CPU work so far.** Kept:
- Device created with `PREVENT_INTERNAL_THREADING_OPTIMIZATIONS` (1.75% → 1.07% on the calm desktop: the driver's worker threads were half the cost).
- Fixed-grid source pacing, so frame rate holds at 30.
- Pointer-only wake-ups paced too.
- Preallocated per-frame NVENC structs.
- 2 encode slots instead of 4 (−6 MB VRAM).

Rejected:
- **NVENC sync mode.** Its blocking `nvEncLockBitstream` spins and holds the D3D11 device lock: ~45% more CPU per frame, and capture stalls of up to 240 ms.

**Open:** after the M5-era CPU work the worst case sits at ~1.0% of one core on both WGC and the DXGI fallback, right at the < 1% budget.
3. **M2 Replay:** video ring buffer + MP4 mux on hotkey. Clips play in Windows Media Player, VLC, Discord. 🟡 2026-12-11. The tray app records from launch (pausing stops capture entirely). Alt+F9 snapshots the ring and writes a faststart `hvc1` MP4 on a background thread, then plays the sound. Measured: a 60.2 s clip saved in 39 ms, a 24.6 s clip in 8 ms; 0 drops at ~29.4 fps; all frames decode (ffprobe/ffmpeg). The ring is 79 MB for 60 s at 8 Mbps and evicts whole GOPs only. After a static stretch the old starting IDR is pulled forward to the window start (−2 s), and the last frame lasts until the moment of saving. A failed capture start shows on the tray tooltip and retries every 30 s. DXGI `ACCESS_LOST` now re-duplicates immediately (gaps went from ~0.55 s to ~0). Playback confirmed by the user in a desktop player (video only, as expected before M3 audio). **Not yet verified:** VLC and Discord specifically, and pause/resume and clip-length changes from the tray menu. **Over budget:** private memory is ~178 MB (79 MB ring + ~95 MB mostly NVIDIA driver/NVENC session; working set ~86 MB) against the < 30 MB non-ring target. Investigate in M5.
4. **M3 Audio:** WASAPI loopback + mic → PCM rings → AAC on save, 3 tracks, A/V sync within one frame. ✅ 2026-12-11. Event-driven WASAPI shared mode at 48 kHz s16 via `AUTOCONVERTPCM` (system stereo loopback, mic mono). Packets are stored raw with their QPC timestamps (rings: 12 MB system + 6 MB mic for 60 s). At save time each packet is placed at its own timestamp: silence where nothing played, and packets within 2 ms are butted together. The tracks are encoded in parallel with the Windows Media Foundation AAC encoder (LC, 160/96 kbps). Track order: Mix (default) / System audio / Microphone, as alternates; with the mic off, just System audio. The edit-list priming is 0 (measured: that encoder already trims its delay). **Measured:** A/V offset over 25 flash/beep pairs, mean 0.7 ms (range −35…+17 ms, within ±1 frame of capture quantization); no drift (periods 1.00055 vs 0.99992 s); the System track has no dropouts. The holes in the Mix track during that test were the mic picking up the speakers. A 60.7 s clip with 3 tracks saved in 834 ms; app CPU 1.28% of a core on a calm desktop; private memory 197 MB. **Unexplained once:** the first run that opened the mic had pipeline stalls of up to 1.25 s and the hotkey didn't save; the next three runs were clean. **Not handled yet (M4):** switching the default audio device mid-session (loopback stays on the old device until the stream breaks).
5. **M4 Hardening:** device loss, display changes, secure desktop, monitor selection, HDR detection notice. 🟡 2026-12-11.
   - **Broken pipeline:** the pipeline reports a fatal error once, when the D3D device is removed (`GetDeviceRemovedReason`), after 30 failed frames in a row, when the WGC capture item closes (monitor unplugged), or when duplication finds the device removed. A capture thread posts `WM_PIPELINE_FAILED`; the app tears everything down and rebuilds with backoff (2 s, 5 s, 10 s, then 30 s). The backoff only resets after a run of more than 60 s, so a pipeline that keeps breaking settles at every 30 s. The tooltip shows the reason meanwhile, and the rings and saving keep working.
   - **Display changes:** `WM_DISPLAYCHANGE` is debounced by 1.5 s. Capture is rebuilt only if the selected monitor's size changed or it disappeared (falling back to the primary). If the encoded size changes, the video ring is cleared so a clip never mixes parameter sets.
   - **Secure desktop (UAC, lock screen):** duplication retries cap at 1 s (was 10 s), so capture resumes within about a second.
   - **Audio:** each capture thread checks the default device ID every 2 s and reopens on the new device (speakers → headphones, mic swap).
   - **Monitor selection:** a tray submenu lists monitors (size, primary); choosing one rebuilds capture.
   - **HDR:** detected via `IDXGIOutput6` colour space; the tooltip says "HDR on: colors may look off" (capture stays SDR).
   - **Tested:** forced failures via `QC_TEST_FAIL_AFTER=<frames>` (rebuilt after 2/5/10 s; a clip saved mid-outage spanning 4 pipeline sessions decoded fully); a burst of display-change messages handled once with no needless rebuild; no false HDR flag on an SDR display. **Real resolution change** 1920×1080 → 1280×720 → back: capture was rebuilt each way within ~1 s, the ring cleared, and clips saved at 720p and at 1080p both decode. Duplication now compares the re-duplicated mode with the pipeline size and rebuilds at once, instead of after 30 failed frames; `DXGI_ERROR_INVALID_CALL` during a mode switch counts as a normal loss. **GPU driver reset** (Win+Ctrl+Shift+B while recording, 2026-12-11): capture was rebuilt by itself within ~2 s and recording continued (the reset also dropped the display to 1024×768, which Windows did, not QuietClip). **Switching the default audio output** while recording (headset → monitor HDMI audio → back, 2026-12-12): the log shows "default system audio device changed, switching" both ways, and the saved clip's System track has sound throughout, including the 7 s on the other device; there is a gap of about 1 s after a switch, up to the 2 s polling interval. **Lock screen** tested for real on 2026-12-12 (see M6). **Deferred past v0.1 by the owner (2026-12-12):** a real UAC prompt (the same secure-desktop path as the lock screen) and a second monitor.
6. **M5 Gate:** `bench/bench.ps1` passes. Every later change must keep passing it.
   - **Method (changed from "2 games"):** the dev machine has no game with a repeatable built-in benchmark, so the gate uses `gpuload.exe` (`src/bin/gpuload.rs`): a 1280×720 window rendering frames of fixed, frame-index-only GPU cost, uncapped (flip-discard, tearing), ~166 fps on a GTX 1650 SUPER at 640 iterations. That's GPU-bound like a game, and identical every run. 10 runs with QuietClip recording and 10 without, 12 s each (2 s discarded), in ABBA order, after a 45 s GPU warm-up. Welch's t-test on average FPS and 1% lows; PASS = for both metrics the 95% CI of the difference includes 0 AND the mean drop is ≤ 0.5%.
   - **First run (no warm-up): FAIL.** Average FPS −0.23% (CI −0.51…+0.05%, ok); 1% lows −1.84% (CI −6.1…+2.4%, not significant, but over 0.5%). The first four pairs had unstable 1% lows on both sides (147–157 fps) while GPU clocks settled; pairs 5–10 were steady at ~163 for both. Hence the warm-up, which was added before rerunning the whole gate.
   - **⚠️ INVALID (found after release):** the QuietClip log shows desktop duplication delivered **0 frames in every session from 18:14 on** (ffmpeg ddagrab also got nothing: the display was asleep). Both gate runs below therefore measured QuietClip idling, not capturing; they are kept for the record but prove nothing about capture cost. `bench.ps1` now aborts if an "on" run captured fewer than 10 frames per second of runtime. M5 is back to open until the gate is rerun with the display awake.
   - **Gate run (with warm-up, release candidate 0.1.0): PASS.** Average FPS 166.10 → 166.00, −0.06% (95% CI −0.15…+0.02%); 1% lows 163.27 → 163.16, −0.07% (CI −0.24…+0.10%); run-to-run sd 0.1–0.2%. QuietClip's impact on a GPU-bound ~166 fps load is indistinguishable from zero.
   - **Gate run on the 0.1.0 release binary** (after the static-screen fix): **PASS.** Average FPS 166.06 → 165.95, −0.06% (CI −0.37…+0.24%); 1% lows 161.83 → 161.15, −0.42% (CI −3.32…+2.47%); run-to-run sd 3% on 1% lows (noisier than the previous run).
   - **Guarded gate rerun with real capture (2026-12-11 20:11, after the CPU change): FAIL.** Average FPS 162.88 → 140.26, −13.89% (95% CI −15.91…−11.87%, t=−15.5); 1% lows 150.35 → 132.70, −11.74%. **Diagnosis** (12 s each, after warm-up): nothing 163.9 fps; QuietClip recording 139.8; FFmpeg `ddagrab`+NVENC (no QuietClip) 139.2; QuietClip pipeline on the synthetic source (no duplication) 162.1; `ddagrab` at 5 fps 141.3 and at 1 fps 141.1. **An open DXGI Desktop Duplication session costs ~14% FPS in this GPU-bound windowed load regardless of capture rate**; QuietClip's own pipeline costs ~1%. The fallback therefore cannot meet the gate. The tooltip and log now warn when it's active, and the README documents re-enabling CaptureService.
   - **Guarded gate on WGC (2026-12-12 12:57, CaptureService re-enabled): FAIL.** Average FPS 163.53 → 153.18, −6.33% (95% CI −12.30…−0.36%; one "on" run fell to 115 fps; median run −3.9%); 1% lows 150.36 → 131.19, −12.75% (CI −17.01…−8.49%). **Diagnosis** (2 interleaved rounds, 12 s each, means): nothing 164.1 fps / 1% low 152.6; QuietClip (WGC) 158.2 / 134.9; FFmpeg `gfxcapture` (WGC) + `hevc_nvenc` at 30 fps 158.1 / 132.5, without cursor 158.2 / 132.6; the same at 1 fps 163.5 / 140.3; QuietClip synthetic source (convert + encode only) 162.1 / 139.2. **QuietClip on WGC costs exactly what FFmpeg's WGC capture costs** (~−3.6% average, ~−12% 1% lows). Unlike Desktop Duplication, the cost scales with the capture rate (1 fps: −0.4%). Roughly a third of the average drop is the video-processor + NVENC work (synthetic −1.3%); the rest is WGC delivering 30 full-resolution frames a second.
   - **Gate restated (owner's decision, 2026-12-12):** the baseline is now a reference capture of the same monitor, FFmpeg `gfxcapture` (WGC, 30 fps) + `hevc_nvenc` P1 8 Mbps (`bench.ps1 -Reference <ffmpeg.exe>`). PASS = for both metrics QuietClip is not significantly worse (95% CI not entirely below 0) AND the mean drop is ≤ 0.5%.
   - **Restated gate, run 1 (13:18): FAIL.** Average −1.53% (CI −4.71…+1.64%), 1% lows −1.41% (CI −4.89…+2.06%). Nine of ten "on" runs within ~0.2% of the reference; on-run 3 fell to 136 fps with a clean QuietClip log (still on WGC, 366 frames, 0 errors). The Epic Games launcher was running. Unexplained; kept as measured.
   - **Restated gate, run 2 (13:27, Epic launcher closed): PASS.** Average 152.25 → 154.10, +1.22% (CI −8.54…+10.98%); 1% lows 123.06 → 128.27, +4.23% (CI −8.13…+16.59%). Pair 5 was disturbed on both sides (reference 98.1 fps, QuietClip 123.0), which widens the CIs and flatters QuietClip. Without pair 5: average 158.27 → 157.56 (−0.45%), 1% lows 129.50 → 130.07 (+0.44%): still a pass, but close to the 0.5% line.
   - ✅ M5 done on the WGC path. **Open:** whole-run dips of unknown cause appear in about one run in ten on this machine, on both sides (off-run 5 here, on-run 3 in run 1, a 115 fps on-run in the first WGC gate). The DXGI fallback fails the gate (−14%) and stays documented as such.
7. **M6 Release:** what it takes for other people to install and trust it. M5 is the "it's good" bar; M6 is the "others can use it" bar. ✅ 2026-12-11: **v0.1.0 released** at https://github.com/alxwuz/quietclip/releases/tag/v0.1.0 (single exe + SHA256SUMS, checksum verified after upload). Done: license (PolyForm Noncommercial 1.0.0, commercial use by separate license), third-party notices, README, CHANGELOG, RELEASING.md, `tools/package.ps1`, tray "Remove QuietClip…", version in the tooltip; commit history uses the GitHub noreply address. **Deferred by decision:** code signing (shipped unsigned; the README explains the SmartScreen prompt). **Playback tested:** VLC 3 (2026-12-12): a 22 s clip opened with all 4 tracks (HEVC + Mix/System/Microphone, Mix on by default), GPU-decoded (d3d11va), played in real time with 0 late or dropped frames; a Chromium browser (the engine Discord uses): a 60 s clip at 1920×1080 with 0 dropped frames. GPU driver reset and audio-device switching were tested for real (see M4). **Lock screen** (Win+L for 9.5 s while recording on WGC, 2026-12-12): QuietClip kept running (0 errors, 0 dropped); WGC delivers no frames from the secure desktop, so the keepalive re-encoded the last frame every 2 s during the lock; live frames resumed within ~1 s of unlocking (log timestamps have 1 s resolution); the 18 s clip saved afterwards decodes fully, with strictly increasing timestamps. **Deferred past v0.1 by the owner (2026-12-12):** a second monitor and a clean Windows install (no second monitor or spare machine/VM available), and code signing (needs a purchased certificate). Also deferred: a real UAC prompt (see M4) and the Discord desktop app itself (not installed; its Chromium engine passed). The owner confirmed these items are out of scope for v0.1, so M0–M6 count as finished for v0.1. (WGC was measured on 2026-12-12 after re-enabling CaptureService; see M5.)
   - **Code signing:** sign the exe. An unsigned exe that starts with Windows and records the screen triggers SmartScreen and antivirus heuristics. Needs a certificate the owner buys (OV or EV; Azure Trusted Signing is an option).
   - **Distribution:** GitHub Releases with a versioned single exe plus SHA-256, a semver version embedded in the exe (shown in the tray tooltip/About), and a CHANGELOG.
   - **README:** what it does, requirements (Windows 11, NVIDIA GPU for v1; 24H2+ recommended), config reference, the DXGI fallback for debloated Windows, the known limits (exclusive fullscreen, DRM black frames, display off = no frames), and where clips, config and logs live.
   - **License** for QuietClip's own code (vendored `nvEncodeAPI.h` is MIT; keep its notice).
   - **Uninstall without an installer:** a tray "Remove QuietClip…" action that deletes the Run key and offers to delete config and logs (never clips), then quits.
   - **Release checklist:** clean-machine test (fresh Windows 11 VM with an NVIDIA GPU or passthrough), the M5 benchmark re-run on the release build, and a test clip played in Windows Media Player, VLC, a browser and Discord.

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
