//! Always-on recorder: video pipeline + WASAPI capture → RAM rings; save = snapshot,
//! AAC-encode the audio window, and mux on a background thread.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::audio::{self, Source};
use crate::config::Config;
use crate::mp4::{self, AudioTrack, Sample};
use crate::pipeline::{self, Pipeline};
use crate::ring::VideoRing;
use crate::{log, util};

/// The clip may start up to this long before the requested window (latest IDR before it).
const IDR_SLACK: i64 = 20_000_000;
/// Encoder delay to trim via the edit list (48 kHz frames). Measured 0 for the Windows
/// AAC encoder: a click at input sample 24000 decodes at exactly 24000 with no trim
/// (`cargo test write_priming_probe_file -- --ignored`, then decode with ffmpeg).
pub const AAC_PRIMING: u32 = 0;

/// QPC "now" in 100 ns units: the same clock as capture timestamps.
pub fn now_100ns() -> i64 {
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (c as i128 * 10_000_000 / f.max(1) as i128) as i64
}

type Ring = Arc<Mutex<VideoRing>>;

pub struct Recorder {
    video: Ring,
    system: Ring,
    mic: Ring,
    pipeline: Option<Pipeline>,
    system_cap: Option<audio::Capture>,
    mic_cap: Option<audio::Capture>,
    saving: Arc<AtomicBool>,
    size: (u32, u32),
    pub method: &'static str,
    /// Captured monitor size and HDR state of the running pipeline.
    pub src_size: (u32, u32),
    pub hdr: bool,
}

fn video_ring(cfg: &Config) -> VideoRing {
    let max_kbps = cfg.bitrate_kbps / 4 * 5; // the encoder's VBR ceiling
    VideoRing::new(VideoRing::bytes_for(max_kbps, cfg.clip_seconds), cfg.clip_seconds + 2)
}

fn log_rings(cfg: &Config, v: &VideoRing, s: &VideoRing, m: &VideoRing) {
    log!(
        "rings for {} s: video {:.0} MB, system audio {:.0} MB, mic {:.0} MB",
        cfg.clip_seconds,
        v.capacity() as f64 / 1e6,
        s.capacity() as f64 / 1e6,
        m.capacity() as f64 / 1e6
    );
}

impl Recorder {
    pub fn new(cfg: &Config) -> Self {
        let (v, s, m) = (video_ring(cfg), audio::new_ring(Source::System, cfg.clip_seconds), audio::new_ring(Source::Mic, cfg.clip_seconds));
        log_rings(cfg, &v, &s, &m);
        Recorder {
            video: Arc::new(Mutex::new(v)),
            system: Arc::new(Mutex::new(s)),
            mic: Arc::new(Mutex::new(m)),
            pipeline: None,
            system_cap: None,
            mic_cap: None,
            saving: Arc::new(AtomicBool::new(false)),
            size: (0, 0),
            method: "",
            src_size: (0, 0),
            hdr: false,
        }
    }

    pub fn is_running(&self) -> bool {
        self.pipeline.is_some()
    }

    pub fn start(&mut self, cfg: &Config, fatal: pipeline::OnFatal) -> Result<(), String> {
        if self.pipeline.is_some() {
            return Ok(());
        }
        let ring = self.video.clone();
        let sink = Box::new(move |data: &[u8], pts: i64, key: bool| {
            if let Ok(mut r) = ring.lock() {
                r.push(data, pts, key);
            }
        });
        let p = pipeline::start(cfg, sink, false, fatal)?;
        // Resolution changed since the last run (display change, other monitor): old GOPs
        // have different parameter sets, so a clip must not span them.
        if self.size != (0, 0) && self.size != p.out_size {
            log!("output size {:?} -> {:?}: clearing the video buffer", self.size, p.out_size);
            if let Ok(mut r) = self.video.lock() {
                r.clear();
            }
        }
        self.size = p.out_size;
        self.src_size = p.src_size;
        self.hdr = p.hdr;
        self.method = p.capture_method;
        self.pipeline = Some(p);
        // Audio failures never block video: each capture thread retries on its own.
        self.system_cap = Some(audio::Capture::start(Source::System, self.system.clone()));
        self.set_mic(cfg.mic);
        Ok(())
    }

    pub fn set_mic(&mut self, on: bool) {
        if on && self.pipeline.is_some() {
            if self.mic_cap.is_none() {
                self.mic_cap = Some(audio::Capture::start(Source::Mic, self.mic.clone()));
            }
        } else {
            self.mic_cap = None;
        }
    }

    pub fn stop(&mut self) {
        self.system_cap = None;
        self.mic_cap = None;
        if let Some(p) = self.pipeline.take() {
            let st = p.stop();
            log!("recorder stopped: {:?}", st);
        }
    }

    /// New clip length: reallocate the rings (their old contents are dropped).
    pub fn resize(&mut self, cfg: &Config) {
        let (v, s, m) = (video_ring(cfg), audio::new_ring(Source::System, cfg.clip_seconds), audio::new_ring(Source::Mic, cfg.clip_seconds));
        log_rings(cfg, &v, &s, &m);
        for (ring, new) in [(&self.video, v), (&self.system, s), (&self.mic, m)] {
            if let Ok(mut r) = ring.lock() {
                *r = new;
            }
        }
    }

    /// Save the last `clip_seconds` on a background thread. `done` runs on that thread.
    /// Returns false if a save is already running.
    pub fn save(&self, cfg: &Config, done: impl FnOnce(Result<(PathBuf, f64), String>) + Send + 'static) -> bool {
        if self.saving.swap(true, Ordering::AcqRel) {
            return false;
        }
        // Make sure packets the encoder has finished are in the ring before snapshotting.
        if let Some(p) = &self.pipeline {
            p.poll();
        }
        let now = now_100ns();
        let job = SaveJob {
            now,
            secs: cfg.clip_seconds,
            fps: cfg.fps.max(1),
            size: self.size,
            dir: cfg.clips_dir(),
            mic: cfg.mic,
            video: self.video.clone(),
            system: self.system.clone(),
            mic_ring: self.mic.clone(),
        };
        let saving = self.saving.clone();
        let spawned = std::thread::Builder::new().name("save".into()).spawn(move || {
            let t0 = std::time::Instant::now();
            let result = job.run();
            if let Ok((path, dur)) = &result {
                log!("saved {} ({dur:.1} s) in {} ms", path.display(), t0.elapsed().as_millis());
            }
            saving.store(false, Ordering::Release);
            done(result);
        });
        if spawned.is_err() {
            self.saving.store(false, Ordering::Release);
            return false;
        }
        true
    }
}

struct SaveJob {
    now: i64,
    secs: u32,
    fps: u32,
    size: (u32, u32),
    dir: PathBuf,
    mic: bool,
    video: Ring,
    system: Ring,
    mic_ring: Ring,
}

impl SaveJob {
    fn run(self) -> Result<(PathBuf, f64), String> {
        // Copy everything out under the locks first, then work without holding them.
        let snap = self.video.lock().ok().and_then(|r| r.snapshot(self.now, self.secs)).ok_or("nothing recorded yet")?;
        let sys_packets = audio::snapshot(&self.system, self.now, self.secs);
        let mic_packets = if self.mic { audio::snapshot(&self.mic_ring, self.now, self.secs) } else { Vec::new() };

        let (pts, last) = retime(&snap.samples.iter().map(|e| e.pts).collect::<Vec<_>>(), self.now, self.secs, self.fps);
        let samples: Vec<Sample> = snap
            .samples
            .iter()
            .zip(&pts)
            .map(|(e, &pts)| Sample { data: &snap.data[e.offset..e.offset + e.len], pts, key: e.key })
            .collect();

        // Audio covers exactly the video's timeline: [first video pts, + video duration].
        let t0 = pts[0];
        let dur = pts[pts.len() - 1] - t0 + last;
        let frames = (dur as i128 * audio::RATE as i128 / 10_000_000) as usize;
        // The encoder delays its output by AAC_PRIMING frames; the edit list skips exactly
        // those, so presentation time 0 is PCM frame 0, which is video time 0 (t0).
        let system = audio::render(&sys_packets, 2, t0, frames);
        // (name, pcm, channels, default track)
        let mut jobs: Vec<(&str, Vec<i16>, u16, bool)> = Vec::new();
        if self.mic {
            let mic = audio::render(&mic_packets, 1, t0, frames);
            jobs.push(("Mix", audio::mix(&system, &mic), 2, true));
            jobs.push(("System audio", system, 2, false));
            jobs.push(("Microphone", mic, 1, false));
        } else {
            jobs.push(("System audio", system, 2, true));
        }
        // The tracks are independent: encode them in parallel so saving stays under 1 s.
        let results: Vec<Result<audio::Aac, String>> = std::thread::scope(|s| {
            let handles: Vec<_> = jobs.iter().map(|(_, pcm, ch, _)| s.spawn(move || audio::encode_aac(pcm, *ch))).collect();
            handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("AAC thread panicked".into()))).collect()
        });
        let mut encoded: Vec<(&str, audio::Aac, bool)> = Vec::new();
        for ((name, _, _, default), r) in jobs.iter().zip(results) {
            encoded.push((name, r?, *default));
        }
        let tracks: Vec<AudioTrack> = encoded
            .iter()
            .map(|(name, a, enabled)| AudioTrack {
                name,
                frames: &a.frames,
                channels: a.channels,
                bitrate: a.bitrate,
                enabled: *enabled,
                priming: AAC_PRIMING,
            })
            .collect();

        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let mut path = self.dir.join(format!("{}.mp4", util::timestamp()));
        let mut n = 2;
        while path.exists() {
            path = self.dir.join(format!("{}_{n}.mp4", util::timestamp()));
            n += 1;
        }
        let secs = mp4::write(&path, &samples, self.size.0, self.size.1, last, &tracks)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok((path, secs))
    }
}

/// Clip timestamps for saving at `now`:
/// - after a long static stretch the starting IDR can be far older than the window, so
///   samples are pulled forward to at most `IDR_SLACK` before it (clip = requested
///   length, not minutes of one frozen frame);
/// - timestamps stay strictly increasing (> one 90 kHz tick apart);
/// - the last frame lasts until `now` (a static screen produces no new frames),
///   between one frame interval and the clip length.
/// Returns the new pts list and the last sample's duration (100 ns units).
fn retime(pts: &[i64], now: i64, secs: u32, fps: u32) -> (Vec<i64>, i64) {
    let floor = now - secs as i64 * 10_000_000 - IDR_SLACK;
    let mut prev = i64::MIN;
    let out: Vec<i64> = pts
        .iter()
        .map(|&p| {
            let mut p = p.max(floor);
            if p <= prev {
                p = prev + 112;
            }
            prev = p;
            p
        })
        .collect();
    let last = (now - prev).clamp(10_000_000 / fps.max(1) as i64, secs as i64 * 10_000_000);
    (out, last)
}

#[cfg(test)]
mod tests {
    use super::retime;

    const S: i64 = 10_000_000;

    #[test]
    fn normal_clip_is_untouched() {
        let pts: Vec<i64> = (0..90).map(|i| 100 * S + i * S / 30).collect();
        let now = pts[89] + S / 30;
        let (out, last) = retime(&pts, now, 60, 30);
        assert_eq!(out, pts);
        assert_eq!(last, S / 30);
    }

    #[test]
    fn stale_idr_after_static_screen_is_pulled_forward() {
        // IDR 10 minutes ago, then nothing until 5 s ago; save a 60 s clip now.
        let now = 1000 * S;
        let pts = vec![now - 600 * S, now - 600 * S + S / 30, now - 5 * S];
        let (out, last) = retime(&pts, now, 60, 30);
        let floor = now - 62 * S;
        assert_eq!(out[0], floor);
        assert_eq!(out[1], floor + 112); // also pulled forward, still increasing
        assert_eq!(out[2], now - 5 * S);
        assert_eq!(last, 5 * S); // last frame shown until the save
    }

    #[test]
    fn last_duration_is_capped_at_clip_length() {
        let now = 1000 * S;
        let (out, last) = retime(&[now - 900 * S], now, 30, 30);
        assert_eq!(out[0], now - 32 * S);
        assert_eq!(last, 30 * S);
    }
}
