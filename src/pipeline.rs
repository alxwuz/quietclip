//! Capture → convert → encode, all on the GPU. The capture callback thread does the
//! (cheap) conversion blit and encoder submit; packets come out on the encoder's thread.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::capture::{self, Capture, Frame};
use crate::config::Config;
use crate::encode::nvenc::Nvenc;
use crate::encode::{Encoder, Settings, Sink};
use crate::gpu::{self, Converter, Gpu};
use crate::log;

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
    // Keep the device alive for as long as the converter/encoder use it.
    _gpu: Gpu,
}
unsafe impl Send for State {}

impl State {
    fn on_frame(&mut self, f: Frame) {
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
            if self.stats.errors == 0 {
                log!("convert failed: {e}");
            }
            self.stats.errors += 1;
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
                self.stats.submitted += 1;
                let us = t0.elapsed().as_micros() as u64;
                self.stats.submit_us_total += us;
                self.stats.submit_us_max = self.stats.submit_us_max.max(us);
            }
            Err(e) => {
                if self.stats.errors == 0 {
                    log!("encode failed: {e}");
                }
                self.stats.errors += 1;
            }
        }
    }
}

pub struct Pipeline {
    capture: Option<Capture>,
    state: Arc<Mutex<State>>,
    pub src_size: (u32, u32),
    pub out_size: (u32, u32),
    pub adapter: String,
    pub encoder: &'static str,
    pub capture_method: &'static str,
}

pub fn start(cfg: &Config, sink: Sink, synthetic: bool) -> Result<Pipeline, String> {
    let gpu = gpu::open(cfg.monitor).map_err(|e| format!("D3D11 device: {e}"))?;
    let src = gpu.monitor_size;
    let out = gpu::output_size(src, cfg.max_height);
    let settings = Settings { size: out, fps: cfg.fps, bitrate_kbps: cfg.bitrate_kbps };
    let enc: Box<dyn Encoder> = Box::new(Nvenc::new(&gpu, settings, sink)?);
    let conv = Converter::new(&gpu, src, out, cfg.fps, enc.input_textures()).map_err(|e| format!("video processor: {e}"))?;
    let adapter = gpu.adapter_name.clone();
    let encoder = enc.name();

    let state = Arc::new(Mutex::new(State {
        conv,
        enc: Some(enc),
        last_pts: 0,
        last_idr: None,
        min_interval: 10_000_000 / cfg.fps.max(1) as i64,
        stats: Stats::default(),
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
        capture::start(&gpu_ref._gpu, cfg.fps, on_frame)
    }
    .map_err(|e| format!("capture: {e}"))?;
    if capture.self_paced {
        gpu_ref.min_interval = 0; // the backend already paces; timestamps alone are too jittery
    }
    drop(gpu_ref);
    let capture_method = capture.method;
    log!("pipeline: {} {}x{} -> {}x{} @{}fps, {} -> {}", adapter, src.0, src.1, out.0, out.1, cfg.fps, capture_method, encoder);
    Ok(Pipeline { capture: Some(capture), state, src_size: src, out_size: out, adapter, encoder, capture_method })
}

impl Pipeline {
    pub fn stats(&self) -> Stats {
        self.state.lock().map(|s| s.stats.clone()).unwrap_or_default()
    }

    /// Stop capture, drain the encoder, and return final stats.
    pub fn stop(mut self) -> Stats {
        self.capture.take(); // no more callbacks after this
        let enc = self.state.lock().ok().and_then(|mut s| s.enc.take());
        drop(enc); // drains in-flight frames through the sink
        self.stats()
    }
}
