//! Capture → convert → encode, all on the GPU. The capture callback thread does the
//! (cheap) conversion blit and encoder submit; packets come out on the encoder's thread.

use std::sync::{Arc, Mutex};
use std::time::Instant;

pub use crate::capture::OnFatal;

use crate::capture::{self, Capture, Frame};
use crate::config::Config;
use crate::encode::nvenc::Nvenc;
use crate::encode::{Encoder, Settings, Sink};
use crate::gpu::{self, Converter, Gpu};
use crate::log;

/// This many failed frames in a row means the pipeline is broken (restart it).
const MAX_CONSECUTIVE_ERRORS: u32 = 30;

/// Force an IDR this often (100 ns units) so a clip can start within 2 s of any point.
const IDR_INTERVAL: i64 = 20_000_000;

#[derive(Default, Debug, Clone)]
pub struct Stats {
    pub delivered: u64,
    pub submitted: u64,
    pub dropped_rate: u64,
    pub dropped_busy: u64,
    pub errors: u64,
    pub submit_us_total: u64,
    pub submit_us_max: u64,
    /// Keyframes re-encoded from the last frame because the screen was static.
    pub keepalive: u64,
    /// Portion of submit_us_total spent issuing the video-processor blit.
    pub blt_us_total: u64,
}

/// CPU cycles used by the calling thread so far (diagnostics, logged at shutdown).
pub fn thread_cycles() -> u64 {
    let mut c = 0u64;
    unsafe {
        let _ = windows::Win32::System::WindowsProgramming::QueryThreadCycleTime(
            windows::Win32::System::Threading::GetCurrentThread(),
            &mut c,
        );
    }
    c
}

struct State {
    conv: Converter,
    /// Taken out on stop so the encoder drains even if WinRT still holds the callback.
    enc: Option<Box<dyn Encoder>>,
    last_pts: i64,
    last_idr: Option<i64>,
    min_interval: i64,
    stats: Stats,
    consecutive_errors: u32,
    fatal: OnFatal,
    fatal_sent: bool,
    /// Test hook (`QC_TEST_FAIL_AFTER=<frames>`): report a fatal error after N frames.
    fail_after: Option<u64>,
    /// Encoder slot holding the last converted frame. Its texture stays intact until the
    /// slot is reused for a new frame, so when the screen has been static for IDR_INTERVAL
    /// (capture delivers nothing then) it is re-encoded as a keyframe: the buffer always
    /// holds a recent keyframe and a static screen still saves a clip.
    last_slot: Option<usize>,
    // Keep the device alive for as long as the converter/encoder use it.
    _gpu: Gpu,
}
unsafe impl Send for State {}

impl State {
    /// Count a failed frame; report the pipeline as broken (once) when the GPU device is
    /// gone or failures keep coming. The app then rebuilds everything from scratch.
    fn on_error(&mut self, what: &str, e: &str) {
        if self.stats.errors == 0 {
            log!("{what} failed: {e}");
        }
        self.stats.errors += 1;
        self.consecutive_errors += 1;
        let removed = unsafe { self._gpu.device.GetDeviceRemovedReason() }.err();
        if let Some(r) = removed {
            self.report_fatal(format!("GPU device lost ({r})"));
        } else if self.consecutive_errors >= MAX_CONSECUTIVE_ERRORS {
            self.report_fatal(format!("{what} keeps failing: {e}"));
        }
    }

    fn report_fatal(&mut self, reason: String) {
        if !self.fatal_sent {
            self.fatal_sent = true;
            log!("pipeline broken: {reason}");
            (self.fatal)(reason);
        }
    }

    fn on_frame(&mut self, f: Frame) {
        if self.fatal_sent {
            return;
        }
        if self.fail_after.is_some_and(|n| self.stats.submitted >= n) {
            self.report_fatal("test failure (QC_TEST_FAIL_AFTER)".into());
            return;
        }
        self.stats.delivered += 1;
        // Backstop for builds without MinUpdateInterval: enforce the frame rate here.
        if self.last_pts != 0 && f.pts - self.last_pts < self.min_interval * 9 / 10 {
            self.stats.dropped_rate += 1;
            return;
        }
        let Some(enc) = self.enc.as_mut() else { return };
        let Some(slot) = enc.acquire() else {
            self.stats.dropped_busy += 1;
            return;
        };
        let t0 = Instant::now();
        if let Err(e) = self.conv.blt(f.texture, f.content, slot) {
            enc.release(slot);
            self.on_error("convert", &e.to_string());
            return;
        }
        self.stats.blt_us_total += t0.elapsed().as_micros() as u64;
        let force_idr = self.last_idr.is_none_or(|t| f.pts - t >= IDR_INTERVAL);
        match enc.submit(slot, f.pts, force_idr) {
            Ok(()) => {
                if force_idr {
                    self.last_idr = Some(f.pts);
                }
                self.last_pts = f.pts;
                self.last_slot = Some(slot);
                self.stats.submitted += 1;
                self.consecutive_errors = 0;
                let us = t0.elapsed().as_micros() as u64;
                self.stats.submit_us_total += us;
                self.stats.submit_us_max = self.stats.submit_us_max.max(us);
            }
            Err(e) => self.on_error("encode", &e),
        }
    }

    /// Called every ~500 ms. Re-encodes the last frame as a keyframe if nothing was
    /// submitted for IDR_INTERVAL. A plain GPU copy plus one encode: no capture or convert.
    fn keepalive(&mut self, now: i64) {
        let Some(enc) = self.enc.as_mut() else { return };
        enc.poll(); // deliver the last packets promptly even when no new frame arrives
        let Some(last) = self.last_slot else { return };
        if self.fatal_sent || now - self.last_pts < IDR_INTERVAL {
            return;
        }
        let Some(slot) = enc.acquire() else { return };
        if slot != last {
            unsafe { self._gpu.context.CopyResource(&enc.input_textures()[slot], &enc.input_textures()[last]) };
        }
        match enc.submit(slot, now, true) {
            Ok(()) => {
                self.last_pts = now;
                self.last_idr = Some(now);
                self.last_slot = Some(slot);
                self.stats.keepalive += 1;
            }
            Err(e) => self.on_error("keepalive encode", &e),
        }
    }
}

pub struct Pipeline {
    capture: Option<Capture>,
    keepalive: Option<(Arc<std::sync::atomic::AtomicBool>, std::thread::JoinHandle<()>)>,
    state: Arc<Mutex<State>>,
    pub src_size: (u32, u32),
    pub out_size: (u32, u32),
    pub adapter: String,
    pub encoder: &'static str,
    pub capture_method: &'static str,
    pub hdr: bool,
}

/// `fatal` is called (once, from a capture thread) if the pipeline breaks for good.
pub fn start(cfg: &Config, sink: Sink, synthetic: bool, fatal: OnFatal) -> Result<Pipeline, String> {
    let mem = |stage: &str| {
        let (p, w) = crate::util::memory_mb();
        log!("memory {stage}: private {p:.1} MB, working set {w:.1} MB");
    };
    mem("before pipeline");
    let gpu = gpu::open(cfg.monitor).map_err(|e| format!("D3D11 device: {e}"))?;
    mem("after D3D11 device");
    let src = gpu.monitor_size;
    let out = gpu::output_size(src, cfg.max_height);
    let settings = Settings { size: out, fps: cfg.fps, bitrate_kbps: cfg.bitrate_kbps };
    let enc: Box<dyn Encoder> = Box::new(Nvenc::new(&gpu, settings, sink)?);
    mem("after NVENC session");
    let conv = Converter::new(&gpu, src, out, cfg.fps, enc.input_textures()).map_err(|e| format!("video processor: {e}"))?;
    let adapter = gpu.adapter_name.clone();
    let encoder = enc.name();
    let hdr = gpu.hdr;

    let state = Arc::new(Mutex::new(State {
        conv,
        enc: Some(enc),
        last_pts: 0,
        last_idr: None,
        min_interval: 10_000_000 / cfg.fps.max(1) as i64,
        stats: Stats::default(),
        consecutive_errors: 0,
        fatal: fatal.clone(),
        fatal_sent: false,
        fail_after: std::env::var("QC_TEST_FAIL_AFTER").ok().and_then(|v| v.parse().ok()),
        last_slot: None,
        _gpu: gpu,
    }));
    let st = state.clone();
    let mut gpu_ref = state.lock().unwrap();
    let on_frame = move |f: Frame| {
        if let Ok(mut s) = st.lock() {
            s.on_frame(f);
        }
    };
    let capture = if synthetic {
        capture::start_synthetic(&gpu_ref._gpu, cfg.fps, on_frame)
    } else {
        capture::start(&gpu_ref._gpu, cfg.fps, on_frame, fatal)
    }
    .map_err(|e| format!("capture: {e}"))?;
    if capture.self_paced {
        gpu_ref.min_interval = 0; // the backend already paces; timestamps alone are too jittery
    }
    drop(gpu_ref);
    mem("after capture start");
    let capture_method = capture.method;
    log!(
        "pipeline: {} {}x{} -> {}x{} @{}fps, {} -> {}{}",
        adapter, src.0, src.1, out.0, out.1, cfg.fps, capture_method, encoder, if hdr { " (HDR display)" } else { "" }
    );
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (st2, stop2) = (state.clone(), stop.clone());
    let ka = std::thread::Builder::new()
        .name("keepalive".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(500));
                if let Ok(mut s) = st2.lock() {
                    s.keepalive(crate::recorder::now_100ns());
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Pipeline { keepalive: Some((stop, ka)), capture: Some(capture), state, src_size: src, out_size: out, adapter, encoder, capture_method, hdr })
}

impl Pipeline {
    /// Deliver finished packets now (called before a save snapshot).
    pub fn poll(&self) {
        if let Ok(mut s) = self.state.lock() {
            if let Some(e) = s.enc.as_mut() {
                e.poll();
            }
        }
    }

    pub fn stats(&self) -> Stats {
        self.state.lock().map(|s| s.stats.clone()).unwrap_or_default()
    }

    /// Stop capture, drain the encoder, and return final stats.
    pub fn stop(mut self) -> Stats {
        if let Some((stop, t)) = self.keepalive.take() {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = t.join();
        }
        self.capture.take(); // no more callbacks after this
        let enc = self.state.lock().ok().and_then(|mut s| s.enc.take());
        drop(enc); // drains in-flight frames through the sink
        self.stats()
    }
}
