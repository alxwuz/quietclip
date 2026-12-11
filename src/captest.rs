//! Developer check for the video path (milestone M1):
//!   quietclip.exe --capture-test [--synthetic] [seconds] [out.hevc]
//! Records the configured monitor to a raw Annex-B HEVC file and writes a summary
//! (CPU time, frame counts, bitrate) to `<out>.txt` and the log.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

use crate::config::Config;
use crate::{log, pipeline};

fn cpu_100ns() -> u64 {
    let ft = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
    let (mut c, mut e, mut k, mut u) = Default::default();
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
    }
    ft(k) + ft(u)
}

/// Process CPU in TSC cycles: exact, unlike process times, which count 15.6 ms ticks.
fn cycles() -> u64 {
    let mut c = 0u64;
    unsafe {
        let _ = windows::Win32::System::WindowsProgramming::QueryProcessCycleTime(GetCurrentProcess(), &mut c);
    }
    c
}

fn tsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

pub fn run(args: &[String]) -> i32 {
    let synthetic = args.iter().any(|a| a == "--synthetic");
    let args: Vec<String> = args.iter().filter(|a| *a != "--synthetic").cloned().collect();
    let secs: u64 = args.first().and_then(|s| s.parse().ok()).unwrap_or(10);
    let out = PathBuf::from(args.get(1).cloned().unwrap_or_else(|| "capture-test.hevc".into()));
    let summary_path = out.with_extension("txt");
    let result = run_inner(secs, &out, synthetic);
    let text = match &result {
        Ok(s) => s.clone(),
        Err(e) => format!("FAILED: {e}\n"),
    };
    log!("capture-test: {}", text.replace('\n', " | "));
    let _ = std::fs::write(&summary_path, &text);
    if result.is_ok() { 0 } else { 1 }
}

fn run_inner(secs: u64, out: &PathBuf, synthetic: bool) -> Result<String, String> {
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|e| e.to_string())?;
    let cfg = Config::load(&Config::path());

    let bytes = Arc::new(AtomicU64::new(0));
    let packets = Arc::new(AtomicU64::new(0));
    let keys = Arc::new(AtomicU64::new(0));
    let first_last = Arc::new(std::sync::Mutex::new((0i64, 0i64)));
    // Like the M2 ring buffer: copy packets into preallocated RAM; write the file after.
    let cap = (cfg.bitrate_kbps as usize * 1000 / 8) * (secs as usize + 3) * 2;
    let buf = Arc::new(std::sync::Mutex::new(Vec::<u8>::with_capacity(cap)));
    let (b, p, k, fl, bf) = (bytes.clone(), packets.clone(), keys.clone(), first_last.clone(), buf.clone());
    let sink = Box::new(move |data: &[u8], pts: i64, key: bool| {
        bf.lock().unwrap().extend_from_slice(data);
        b.fetch_add(data.len() as u64, Relaxed);
        p.fetch_add(1, Relaxed);
        if key {
            k.fetch_add(1, Relaxed);
        }
        let mut g = fl.lock().unwrap();
        if g.0 == 0 {
            g.0 = pts;
        }
        g.1 = pts;
    });

    let fatal: pipeline::OnFatal = Arc::new(|r: String| log!("capture-test: pipeline reported fatal: {r}"));
    let pipe = pipeline::start(&cfg, sink, synthetic, fatal)?;
    // Skip startup cost (device/encoder creation) in the steady-state CPU number.
    std::thread::sleep(Duration::from_secs(1));
    let cpu0 = cpu_100ns();
    let (cyc0, tsc0) = (cycles(), tsc());
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_secs(secs));
    let cpu = cpu_100ns() - cpu0;
    let tsc_now = tsc();
    let cyc_total = cycles();
    log!("capture-test: process cycles since start {}M (measured window {}M)", cyc_total / 1_000_000, (cyc_total - cyc0) / 1_000_000);
    let cyc_pct = (cyc_total - cyc0) as f64 * 100.0 / (tsc_now - tsc0).max(1) as f64;
    let wall = t0.elapsed().as_secs_f64();
    let (src, dst, adapter, encoder, method) = (pipe.src_size, pipe.out_size, pipe.adapter.clone(), pipe.encoder, pipe.capture_method);
    let st = pipe.stop();
    let mut file = BufWriter::new(File::create(out).map_err(|e| format!("{}: {e}", out.display()))?);
    file.write_all(&buf.lock().unwrap()).map_err(|e| e.to_string())?;

    let n = packets.load(Relaxed);
    let total = bytes.load(Relaxed);
    let (first, last) = *first_last.lock().unwrap();
    let span = ((last - first) as f64 / 1e7).max(0.001);
    let cpu_ms = cpu as f64 / 1e4;
    Ok(format!(
        "adapter: {adapter}\ncapture: {method}\nencoder: {encoder}\ncapture {}x{} -> encode {}x{} @ {} fps target, {} kbps\n\
         measured wall: {wall:.1} s, process CPU: {cpu_ms:.0} ms (tick-based) = {:.2}% of one core\n\
         process CPU (cycle-exact): {cyc_pct:.3}% of one core\n\
         frames: delivered {} | submitted {} | dropped by rate {} | dropped encoder busy {} | errors {}\n\
         convert+encode wall time per frame (mostly waiting on the GPU) avg {:.0} us (blit {:.0} us), max {} us\n\
         output: {n} packets, {} keyframes, {:.2} MB, {:.1} fps over {span:.1} s of content, {:.0} kbps\n\
         file: {}\n",
        src.0, src.1, dst.0, dst.1, cfg.fps, cfg.bitrate_kbps,
        cpu_ms / 10.0 / wall,
        st.delivered, st.submitted, st.dropped_rate, st.dropped_busy, st.errors,
        st.submit_us_total as f64 / st.submitted.max(1) as f64,
        st.blt_us_total as f64 / st.submitted.max(1) as f64,
        st.submit_us_max,
        keys.load(Relaxed), total as f64 / 1e6, n as f64 / span, total as f64 * 8.0 / 1000.0 / span,
        out.display(),
    ))
}
