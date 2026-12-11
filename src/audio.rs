//! Audio: WASAPI capture into PCM rings (no encoding while recording), and on save:
//! cut the clip window out of each ring, mix, and AAC-encode with Media Foundation.
//!
//! Each WASAPI packet is stored with its QPC timestamp (same clock as video), so
//! silence gaps (loopback delivers nothing while nothing plays) and clock drift are
//! resolved at save time by placing every packet at its own timestamp.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX,
    eCapture, eConsole, eRender,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::GUID;

use crate::log;
use crate::ring::VideoRing as PacketRing;

pub const RATE: u32 = 48_000;
const S: i64 = 10_000_000;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Source {
    System,
    Mic,
}

impl Source {
    pub fn channels(self) -> u16 {
        match self {
            Source::System => 2,
            Source::Mic => 1,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Source::System => "system audio",
            Source::Mic => "microphone",
        }
    }
}

/// A PCM ring for one source: s16 interleaved packets, timestamped.
pub fn new_ring(src: Source, secs: u32) -> PacketRing {
    let bytes_per_sec = RATE as usize * src.channels() as usize * 2;
    PacketRing::new(bytes_per_sec * (secs as usize + 3), secs + 2)
}

/// One running WASAPI capture thread.
pub struct Capture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    pub fn start(src: Source, ring: Arc<Mutex<PacketRing>>) -> Capture {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name(format!("audio-{}", src.name()))
            .stack_size(128 * 1024)
            .spawn(move || capture_loop(src, ring, stop2))
            .ok();
        Capture { stop, thread }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn capture_loop(src: Source, ring: Arc<Mutex<PacketRing>>, stop: Arc<AtomicBool>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut last_err = String::new();
    // Re-open the default device whenever the stream breaks (unplugged, device switched
    // off, exclusive-mode app; retry quietly every 2 s) or the default device changes
    // (reopen at once).
    while !stop.load(Ordering::Relaxed) {
        match run_stream(src, &ring, &stop) {
            Ok(End::Stopped) => break,
            Ok(End::DefaultChanged) => {
                log!("audio: default {} device changed, switching", src.name());
                last_err.clear();
            }
            Err(e) => {
                if e != last_err {
                    log!("audio: {} unavailable: {e}", src.name());
                    last_err = e;
                }
                for _ in 0..20 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

enum End {
    Stopped,
    DefaultChanged,
}

/// How often to check whether the user switched the default device.
const DEFAULT_CHECK: Duration = Duration::from_secs(2);

fn device_id(device: &windows::Win32::Media::Audio::IMMDevice) -> String {
    unsafe {
        device
            .GetId()
            .map(|p| {
                let s = p.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
                s
            })
            .unwrap_or_default()
    }
}

fn run_stream(src: Source, ring: &Mutex<PacketRing>, stop: &AtomicBool) -> Result<End, String> {
    unsafe {
        let e = |what: &'static str| move |err: windows::core::Error| format!("{what}: {err}");
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(e("device enumerator"))?;
        let flow = if src == Source::System { eRender } else { eCapture };
        let device = enumerator.GetDefaultAudioEndpoint(flow, eConsole).map_err(e("no default device"))?;
        let id = device_id(&device);
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(e("activate"))?;
        let ch = src.channels();
        // Ask WASAPI to convert to our format (48 kHz s16) so we never resample ourselves.
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: ch,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * ch as u32 * 2,
            nBlockAlign: ch * 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut flags =
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if src == Source::System {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        // 200 ms buffer: few wake-ups, plenty of slack.
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None).map_err(e("initialize"))?;
        let event = CreateEventW(None, false, false, None).map_err(e("event"))?;
        let result = (|| {
            client.SetEventHandle(event).map_err(e("event handle"))?;
            let cap: IAudioCaptureClient = client.GetService().map_err(e("capture client"))?;
            client.Start().map_err(e("start"))?;
            log!("audio: capturing {} (48 kHz, {ch} ch)", src.name());
            let block = ch as usize * 2;
            let mut last_check = std::time::Instant::now();
            while !stop.load(Ordering::Relaxed) {
                if last_check.elapsed() >= DEFAULT_CHECK {
                    last_check = std::time::Instant::now();
                    let now_default = enumerator.GetDefaultAudioEndpoint(flow, eConsole).map(|d| device_id(&d));
                    if now_default.is_ok_and(|d| d != id) {
                        let _ = client.Stop();
                        return Ok(End::DefaultChanged);
                    }
                }
                if WaitForSingleObject(event, 250) != WAIT_OBJECT_0 {
                    continue;
                }
                loop {
                    let n = cap.GetNextPacketSize().map_err(e("packet size"))?;
                    if n == 0 {
                        break;
                    }
                    let (mut data, mut frames, mut bflags, mut qpc) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                    cap.GetBuffer(&mut data, &mut frames, &mut bflags, None, Some(&mut qpc)).map_err(e("get buffer"))?;
                    // Silent packets are skipped: gaps become silence when the clip is cut.
                    if frames > 0 && bflags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 {
                        let bytes = std::slice::from_raw_parts(data, frames as usize * block);
                        if let Ok(mut r) = ring.lock() {
                            r.push(bytes, qpc as i64, true);
                        }
                    }
                    cap.ReleaseBuffer(frames).map_err(e("release buffer"))?;
                }
            }
            let _ = client.Stop();
            Ok(End::Stopped)
        })();
        let _ = CloseHandle(event);
        result
    }
}

// ---- save-time processing ---------------------------------------------------------

/// Packets copied out of a ring for the clip: (pts, s16 interleaved samples).
pub type Packets = Vec<(i64, Vec<i16>)>;

pub fn snapshot(ring: &Mutex<PacketRing>, now: i64, secs: u32) -> Packets {
    let Some(snap) = ring.lock().ok().and_then(|r| r.snapshot(now, secs + 3)) else { return Vec::new() };
    snap.samples
        .iter()
        .map(|e| {
            let b = &snap.data[e.offset..e.offset + e.len];
            (e.pts, b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect())
        })
        .collect()
}

/// Continuous PCM for `[start, start + frames/RATE)`: each packet placed at its own
/// timestamp, silence where nothing was captured. A packet landing within 2 ms of the
/// previous one's end is butted against it, so timestamp jitter can't cause clicks.
pub fn render(packets: &Packets, ch: usize, start: i64, frames: usize) -> Vec<i16> {
    let mut out = vec![0i16; frames * ch];
    let mut prev_end: Option<i64> = None; // in frames, relative to start
    for (pts, samples) in packets {
        let n = (samples.len() / ch) as i64;
        let mut pos = ((*pts - start) as i128 * RATE as i128 / S as i128) as i64;
        if let Some(pe) = prev_end {
            if (pos - pe).abs() <= (RATE / 500) as i64 {
                pos = pe;
            }
        }
        prev_end = Some(pos + n);
        for i in 0..n {
            let f = pos + i;
            if f < 0 || f >= frames as i64 {
                continue;
            }
            let (src, dst) = (i as usize * ch, f as usize * ch);
            out[dst..dst + ch].copy_from_slice(&samples[src..src + ch]);
        }
    }
    out
}

/// Stereo mix of system (stereo) and mic (mono, centered), with saturation.
pub fn mix(system: &[i16], mic: &[i16]) -> Vec<i16> {
    let frames = (system.len() / 2).max(mic.len());
    let mut out = vec![0i16; frames * 2];
    for f in 0..frames {
        let m = mic.get(f).copied().unwrap_or(0) as i32;
        for c in 0..2 {
            let s = system.get(f * 2 + c).copied().unwrap_or(0) as i32;
            out[f * 2 + c] = (s + m).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        }
    }
    out
}

/// AudioSpecificConfig for AAC-LC at 48 kHz.
pub fn audio_specific_config(channels: u16) -> [u8; 2] {
    let v: u16 = (2 << 11) | (3 << 7) | ((channels & 0xf) << 3); // object 2 (LC), freq index 3 (48k)
    v.to_be_bytes()
}

const CLSID_AAC_ENCODER: GUID = GUID::from_u128(0x93af0c51_2275_45d2_a35b_f2ba21caed00);

/// Encoded AAC: raw access units (1024 frames each).
pub struct Aac {
    pub frames: Vec<Vec<u8>>,
    pub channels: u16,
    pub bitrate: u32,
}

/// AAC-LC encode with the Windows Media Foundation encoder (runs on the save thread).
pub fn encode_aac(pcm: &[i16], channels: u16) -> Result<Aac, String> {
    let bitrate = if channels == 1 { 96_000 } else { 160_000 };
    unsafe {
        let e = |what: &'static str| move |err: windows::core::Error| format!("AAC {what}: {err}");
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(e("MFStartup"))?;
        let r = (|| {
            let mft: IMFTransform = CoCreateInstance(&CLSID_AAC_ENCODER, None, CLSCTX_INPROC_SERVER).map_err(e("encoder"))?;
            let out_t = MFCreateMediaType().map_err(e("type"))?;
            out_t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(e("type"))?;
            out_t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).map_err(e("type"))?;
            out_t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(e("type"))?;
            out_t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE).map_err(e("type"))?;
            out_t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32).map_err(e("type"))?;
            out_t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate / 8).map_err(e("type"))?;
            out_t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).map_err(e("type"))?; // raw access units
            mft.SetOutputType(0, &out_t, 0).map_err(e("output type"))?;
            let in_t = MFCreateMediaType().map_err(e("type"))?;
            in_t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(e("type"))?;
            in_t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).map_err(e("type"))?;
            in_t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(e("type"))?;
            in_t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE).map_err(e("type"))?;
            in_t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32).map_err(e("type"))?;
            in_t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, channels as u32 * 2).map_err(e("type"))?;
            in_t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE * channels as u32 * 2).map_err(e("type"))?;
            mft.SetInputType(0, &in_t, 0).map_err(e("input type"))?;
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);

            let out_size = mft.GetOutputStreamInfo(0).map_err(e("stream info"))?.cbSize.max(8192);
            let mut frames = Vec::with_capacity(pcm.len() / channels as usize / 1024 + 4);
            let drain = |mft: &IMFTransform, frames: &mut Vec<Vec<u8>>| -> Result<(), String> {
                loop {
                    let sample = MFCreateSample().map_err(e("sample"))?;
                    let buf = MFCreateMemoryBuffer(out_size).map_err(e("buffer"))?;
                    sample.AddBuffer(&buf).map_err(e("buffer"))?;
                    let mut db = [MFT_OUTPUT_DATA_BUFFER {
                        dwStreamID: 0,
                        pSample: std::mem::ManuallyDrop::new(Some(sample)),
                        dwStatus: 0,
                        pEvents: std::mem::ManuallyDrop::new(None),
                    }];
                    let mut status = 0u32;
                    let r = mft.ProcessOutput(0, &mut db, &mut status);
                    let [mut d] = db;
                    std::mem::ManuallyDrop::drop(&mut d.pEvents);
                    let sample = std::mem::ManuallyDrop::take(&mut d.pSample);
                    match r {
                        Ok(()) => {
                            let b = sample.unwrap().ConvertToContiguousBuffer().map_err(e("output"))?;
                            let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                            b.Lock(&mut p, None, Some(&mut len)).map_err(e("lock"))?;
                            frames.push(std::slice::from_raw_parts(p, len as usize).to_vec());
                            let _ = b.Unlock();
                        }
                        Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                        Err(err) => return Err(format!("AAC ProcessOutput: {err}")),
                    }
                }
            };
            // Feed ~100 ms per input sample.
            let chunk = RATE as usize / 10 * channels as usize;
            for (i, c) in pcm.chunks(chunk).enumerate() {
                let bytes = c.len() * 2;
                let buf = MFCreateMemoryBuffer(bytes as u32).map_err(e("buffer"))?;
                let mut p = std::ptr::null_mut();
                buf.Lock(&mut p, None, None).map_err(e("lock"))?;
                std::ptr::copy_nonoverlapping(c.as_ptr() as *const u8, p, bytes);
                let _ = buf.Unlock();
                buf.SetCurrentLength(bytes as u32).map_err(e("buffer"))?;
                let sample = MFCreateSample().map_err(e("sample"))?;
                sample.AddBuffer(&buf).map_err(e("sample"))?;
                let t = (i * chunk / channels as usize) as i64 * S / RATE as i64;
                let _ = sample.SetSampleTime(t);
                let _ = sample.SetSampleDuration((c.len() / channels as usize) as i64 * S / RATE as i64);
                mft.ProcessInput(0, &sample, 0).map_err(e("ProcessInput"))?;
                drain(&mft, &mut frames)?;
            }
            mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).map_err(e("drain"))?;
            drain(&mft, &mut frames)?;
            Ok(Aac { frames, channels, bitrate })
        })();
        let _ = MFShutdown();
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_places_packets_by_time_and_fills_gaps_with_silence() {
        let start = 100 * S;
        // 10 ms packet at +0, then a gap, then a packet at +50 ms (mono).
        let p = vec![(start, vec![1i16; 480]), (start + S / 20, vec![2i16; 480])];
        let out = render(&p, 1, start, 4800);
        assert!(out[..480].iter().all(|&s| s == 1));
        assert!(out[480..2400].iter().all(|&s| s == 0));
        assert!(out[2400..2880].iter().all(|&s| s == 2));
        assert!(out[2880..].iter().all(|&s| s == 0));
    }

    #[test]
    fn render_butts_jittery_packets_together() {
        let start = 0;
        // Second packet's timestamp is 1 ms late; it should start exactly at frame 480.
        let p = vec![(start, vec![1i16; 960]), (start + S / 100 + S / 1000, vec![2i16; 960])];
        let out = render(&p, 2, start, 1000);
        assert_eq!(out[959], 1);
        assert_eq!(out[960], 2);
        assert_eq!(out[960 + 2 * 48 - 1], 2); // no 48-frame hole
    }

    #[test]
    fn render_clips_packets_outside_the_window() {
        let p = vec![(-S / 100, vec![7i16; 960])]; // starts 10 ms before the window
        let out = render(&p, 1, 0, 960);
        assert!(out[..480].iter().all(|&s| s == 7));
        assert!(out[480..].iter().all(|&s| s == 0));
    }

    #[test]
    fn mix_centers_mic_and_saturates() {
        let out = mix(&[100, -100, i16::MAX, i16::MIN], &[50, 10]);
        assert_eq!(out, vec![150, -50, i16::MAX, i16::MIN + 10]);
    }

    #[test]
    fn asc_for_aac_lc_48k() {
        assert_eq!(audio_specific_config(2), [0x11, 0x90]);
        assert_eq!(audio_specific_config(1), [0x11, 0x88]);
    }

    #[test]
    fn media_foundation_encodes_one_second() {
        let pcm: Vec<i16> = (0..RATE as usize * 2).map(|i| ((i as f32 * 0.05).sin() * 8000.0) as i16).collect();
        let aac = encode_aac(&pcm, 2).expect("AAC encoder available");
        // 48000 frames / 1024 per AAC frame ≈ 47, plus priming/flush frames.
        assert!((46..=50).contains(&aac.frames.len()), "{} frames", aac.frames.len());
        assert!(aac.frames.iter().all(|f| !f.is_empty()));
    }
}
