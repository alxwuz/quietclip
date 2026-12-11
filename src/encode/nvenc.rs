//! NVENC HEVC encoder fed directly with D3D11 NV12 textures (no CPU copies).
//!
//! Async mode: `submit` maps the texture and queues the picture; a dedicated output
//! thread sleeps on the completion event, hands the bitstream to the sink, then unmaps
//! the input and frees the slot. (Sync mode was measured and rejected: its blocking
//! `nvEncLockBitstream` spins and holds the D3D11 device lock, ~45% more CPU per frame
//! and stalls in the capture thread.)

use std::ffi::{CStr, c_void};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, s, w};

use super::nvenc_sys::*;
use super::{Encoder, Settings, Sink};
use crate::gpu::{self, Gpu};
use crate::log;

/// Pictures in flight. A P1 1080p encode takes a few ms, far below a 33 ms frame
/// interval, so two slots suffice; each extra slot costs an NV12 texture (~3 MB VRAM).
const SLOTS: usize = 2;

struct Api {
    _lib: HMODULE,
    fl: Box<FunctionList>,
}
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn load_api() -> Result<Arc<Api>, String> {
    unsafe {
        let lib = LoadLibraryExW(w!("nvEncodeAPI64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            .map_err(|_| "nvEncodeAPI64.dll not found (no NVIDIA driver?)".to_string())?;
        let max_ver: GetMaxSupportedVersionFn = std::mem::transmute(
            GetProcAddress(lib, s!("NvEncodeAPIGetMaxSupportedVersion")).ok_or("NVENC entry point missing")?,
        );
        let create: CreateInstanceFn = std::mem::transmute(
            GetProcAddress(lib, s!("NvEncodeAPICreateInstance")).ok_or("NVENC entry point missing")?,
        );
        let mut v = 0u32;
        if max_ver(&mut v) != NV_ENC_SUCCESS || v < ((API_MAJOR << 4) | API_MINOR) {
            return Err(format!(
                "driver supports NVENC API {}.{}, need {API_MAJOR}.{API_MINOR}: update the NVIDIA driver",
                v >> 4,
                v & 0xf
            ));
        }
        let mut fl = zeroed::<FunctionList>();
        fl.version = FUNCTION_LIST_VER;
        if create(&mut *fl) != NV_ENC_SUCCESS {
            return Err("NvEncodeAPICreateInstance failed".into());
        }
        Ok(Arc::new(Api { _lib: lib, fl }))
    }
}

/// Encoder handle shared with the output thread.
#[derive(Clone)]
struct Session {
    api: Arc<Api>,
    enc: *mut c_void,
}
unsafe impl Send for Session {}

impl Session {
    fn check(&self, status: Status, what: &str) -> Result<(), String> {
        if status == NV_ENC_SUCCESS {
            return Ok(());
        }
        let detail = unsafe {
            self.api
                .fl
                .get_last_error_string
                .map(|f| f(self.enc))
                .filter(|p| !p.is_null())
                .map(|p| CStr::from_ptr(p).to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        Err(format!("{what} failed: NVENCSTATUS {status} {detail}"))
    }
}

macro_rules! call {
    ($s:expr, $f:ident ( $($arg:expr),* ), $what:expr) => {{
        let f = $s.api.fl.$f.ok_or(concat!(stringify!($f), " missing"))?;
        $s.check(unsafe { f($s.enc, $($arg),*) }, $what)
    }};
}

struct Work {
    slot: usize,
    mapped: *mut c_void,
}
unsafe impl Send for Work {}

pub struct Nvenc {
    s: Session,
    textures: Vec<ID3D11Texture2D>,
    registered: Vec<*mut c_void>,
    bitstreams: Vec<*mut c_void>,
    events: Vec<HANDLE>,
    free_rx: Receiver<usize>,
    free_tx: SyncSender<usize>,
    work_tx: Option<SyncSender<Work>>,
    thread: Option<JoinHandle<()>>,
    // Reused every frame: no per-frame allocation on the capture thread.
    pic: Box<PicParams>,
    map: Box<MapInputResource>,
    frame_idx: u32,
}
unsafe impl Send for Nvenc {}

impl Nvenc {
    pub fn new(gpu: &Gpu, settings: Settings, sink: Sink) -> Result<Self, String> {
        let api = load_api()?;
        let (w, h) = settings.size;

        // Open the session on our D3D11 device.
        let mut open = zeroed::<OpenSessionExParams>();
        open.version = OPEN_SESSION_EX_PARAMS_VER;
        open.device_type = DEVICE_TYPE_DIRECTX;
        open.device = gpu.device.as_raw();
        open.api_version = API_VERSION;
        let mut enc = std::ptr::null_mut();
        let open_fn = api.fl.open_encode_session_ex.ok_or("open_encode_session_ex missing")?;
        let status = unsafe { open_fn(&mut *open, &mut enc) };
        if status != NV_ENC_SUCCESS {
            return Err(format!("nvEncOpenEncodeSessionEx failed: NVENCSTATUS {status}"));
        }
        let s = Session { api, enc };
        // From here on, Drop cleans up whatever was created.
        let (free_tx, free_rx) = sync_channel(SLOTS);
        let mut me = Nvenc {
            s: s.clone(),
            textures: Vec::new(),
            registered: Vec::new(),
            bitstreams: Vec::new(),
            events: Vec::new(),
            free_rx,
            free_tx,
            work_tx: None,
            thread: None,
            pic: zeroed(),
            map: zeroed(),
            frame_idx: 0,
        };

        // Start from P1 (fastest) and strip everything that costs extra work or memory.
        let mut preset = zeroed::<PresetConfig>();
        preset.version = PRESET_CONFIG_VER;
        preset.preset_cfg.version = CONFIG_VER;
        let get_preset = s.api.fl.get_encode_preset_config_ex.ok_or("preset fn missing")?;
        s.check(
            unsafe { get_preset(enc, CODEC_HEVC_GUID, PRESET_P1_GUID, TUNING_HIGH_QUALITY, &mut *preset) },
            "nvEncGetEncodePresetConfigEx",
        )?;
        let mut cfg = Box::new(preset.preset_cfg);
        cfg.version = CONFIG_VER;
        cfg.profile_guid = HEVC_PROFILE_MAIN_GUID;
        cfg.gop_length = INFINITE_GOPLENGTH; // IDRs are forced every 2 s of wall time instead
        cfg.frame_interval_p = 1; // no B-frames
        let rc = &mut cfg.rc_params;
        rc.version = RC_PARAMS_VER;
        rc.rate_control_mode = RC_VBR;
        rc.average_bit_rate = settings.bitrate_kbps * 1000;
        rc.max_bit_rate = rc.average_bit_rate / 4 * 5;
        rc.vbv_buffer_size = rc.max_bit_rate; // 1 s
        rc.vbv_initial_delay = rc.max_bit_rate;
        rc.multi_pass = MULTI_PASS_DISABLED;
        rc.flags &= !(RC_ENABLE_AQ | RC_ENABLE_LOOKAHEAD | RC_ENABLE_TEMPORAL_AQ);
        rc.lookahead_depth = 0;
        let hevc = unsafe { &mut cfg.codec.hevc };
        hevc.idr_period = INFINITE_GOPLENGTH;
        hevc.flags |= HEVC_REPEAT_SPSPPS; // every IDR is self-contained, so clips can start there
        hevc.flags = (hevc.flags & !HEVC_CHROMA_FORMAT_MASK) | (1 << HEVC_CHROMA_FORMAT_SHIFT);
        hevc.output_bit_depth = BIT_DEPTH_8;
        hevc.input_bit_depth = BIT_DEPTH_8;
        let vui = &mut hevc.vui;
        vui.video_signal_type_present_flag = 1;
        vui.video_format = VUI_VIDEO_FORMAT_UNSPECIFIED;
        vui.video_full_range_flag = 0;
        vui.colour_description_present_flag = 1;
        vui.colour_primaries = VUI_BT709;
        vui.transfer_characteristics = VUI_BT709;
        vui.colour_matrix = VUI_BT709;

        let mut init = zeroed::<InitializeParams>();
        init.version = INITIALIZE_PARAMS_VER;
        init.encode_guid = CODEC_HEVC_GUID;
        init.preset_guid = PRESET_P1_GUID;
        init.encode_width = w;
        init.encode_height = h;
        init.dar_width = w;
        init.dar_height = h;
        init.frame_rate_num = settings.fps;
        init.frame_rate_den = 1;
        init.enable_encode_async = 1;
        init.enable_ptd = 1;
        init.encode_config = &mut *cfg;
        init.max_encode_width = w;
        init.max_encode_height = h;
        init.tuning_info = TUNING_HIGH_QUALITY;
        call!(s, initialize_encoder(&mut *init), "nvEncInitializeEncoder")?;

        me.textures = gpu::create_nv12_textures(&gpu.device, (w, h), SLOTS).map_err(|e| format!("NV12 textures: {e}"))?;
        for t in &me.textures {
            let mut reg = zeroed::<RegisterResource>();
            reg.version = REGISTER_RESOURCE_VER;
            reg.resource_type = RESOURCE_TYPE_DIRECTX;
            reg.width = w;
            reg.height = h;
            reg.resource_to_register = t.as_raw();
            reg.buffer_format = BUFFER_FORMAT_NV12;
            reg.buffer_usage = BUFFER_USAGE_INPUT_IMAGE;
            call!(s, register_resource(&mut *reg), "nvEncRegisterResource")?;
            me.registered.push(reg.registered_resource);
        }
        for _ in 0..SLOTS {
            let mut bs = zeroed::<CreateBitstreamBuffer>();
            bs.version = CREATE_BITSTREAM_BUFFER_VER;
            call!(s, create_bitstream_buffer(&mut *bs), "nvEncCreateBitstreamBuffer")?;
            me.bitstreams.push(bs.bitstream_buffer);

            let ev = unsafe { CreateEventW(None, false, false, None) }.map_err(|e| e.to_string())?;
            me.events.push(ev);
            let mut ep = zeroed::<EventParams>();
            ep.version = EVENT_PARAMS_VER;
            ep.completion_event = ev.0;
            call!(s, register_async_event(&mut *ep), "nvEncRegisterAsyncEvent")?;
        }
        for i in 0..SLOTS {
            me.free_tx.send(i).unwrap();
        }

        let (work_tx, work_rx) = sync_channel::<Work>(SLOTS);
        let out = OutputThread {
            s: s.clone(),
            bitstreams: me.bitstreams.iter().map(|p| *p as usize).collect(),
            events: me.events.iter().map(|h| h.0 as usize).collect(),
            free_tx: me.free_tx.clone(),
            sink,
        };
        me.thread = Some(
            std::thread::Builder::new()
                .name("nvenc-out".into())
                .stack_size(64 * 1024) // it only waits, copies a pointer and calls the sink
                .spawn(move || out.run(work_rx))
                .map_err(|e| e.to_string())?,
        );
        me.work_tx = Some(work_tx);

        let p = &mut me.pic;
        p.version = PIC_PARAMS_VER;
        p.input_width = w;
        p.input_height = h;
        p.input_pitch = w;
        p.buffer_fmt = BUFFER_FORMAT_NV12;
        p.picture_struct = PIC_STRUCT_FRAME;
        me.map.version = MAP_INPUT_RESOURCE_VER;

        log!("nvenc: HEVC {w}x{h} {}fps {} kbps VBR, P1, no B-frames, async x{SLOTS}", settings.fps, settings.bitrate_kbps);
        Ok(me)
    }
}

struct OutputThread {
    s: Session,
    bitstreams: Vec<usize>,
    events: Vec<usize>,
    free_tx: SyncSender<usize>,
    sink: Sink,
}

impl OutputThread {
    fn run(mut self, work: Receiver<Work>) {
        let mut lock = zeroed::<LockBitstream>();
        for w in work {
            let ev = HANDLE(self.events[w.slot] as *mut c_void);
            // A real sleep until NVENC signals completion; the lock below then never waits.
            unsafe { WaitForSingleObject(ev, 5000) };
            lock.version = LOCK_BITSTREAM_VER;
            lock.flags = 0;
            lock.output_bitstream = self.bitstreams[w.slot] as *mut c_void;
            let s = &self.s;
            let r: Result<(), String> = (|| {
                call!(s, lock_bitstream(&mut *lock), "nvEncLockBitstream")?;
                let data = unsafe {
                    std::slice::from_raw_parts(lock.bitstream_buffer_ptr as *const u8, lock.bitstream_size_in_bytes as usize)
                };
                let key = lock.picture_type == PIC_TYPE_IDR || lock.picture_type == PIC_TYPE_I;
                (self.sink)(data, lock.output_time_stamp as i64, key);
                call!(s, unlock_bitstream(lock.output_bitstream), "nvEncUnlockBitstream")
            })();
            if let Err(e) = r {
                log!("nvenc output: {e}");
            }
            let _ = (|| call!(s, unmap_input_resource(w.mapped), "nvEncUnmapInputResource"))();
            let _ = self.free_tx.send(w.slot);
        }
        log!("nvenc output thread: cycles {}M", crate::pipeline::thread_cycles() / 1_000_000);
    }
}

impl Encoder for Nvenc {
    fn name(&self) -> &'static str {
        "NVENC HEVC"
    }

    fn input_textures(&self) -> &[ID3D11Texture2D] {
        &self.textures
    }

    fn acquire(&mut self) -> Option<usize> {
        self.free_rx.try_recv().ok()
    }

    fn release(&mut self, slot: usize) {
        let _ = self.free_tx.send(slot);
    }

    fn submit(&mut self, slot: usize, pts: i64, force_idr: bool) -> Result<(), String> {
        let s = self.s.clone();
        self.map.registered_resource = self.registered[slot];
        let map: *mut MapInputResource = &mut *self.map;
        if let Err(e) = call!(s, map_input_resource(map), "nvEncMapInputResource") {
            self.release(slot);
            return Err(e);
        }
        let mapped = self.map.mapped_resource;
        let p = &mut self.pic;
        p.encode_pic_flags = if force_idr { PIC_FLAG_FORCEIDR | PIC_FLAG_OUTPUT_SPSPPS } else { 0 };
        p.frame_idx = self.frame_idx;
        p.input_time_stamp = pts as u64;
        p.input_buffer = mapped;
        p.output_bitstream = self.bitstreams[slot];
        p.completion_event = self.events[slot].0;
        self.frame_idx = self.frame_idx.wrapping_add(1);
        let pic: *mut PicParams = &mut *self.pic;
        if let Err(e) = call!(s, encode_picture(pic), "nvEncEncodePicture") {
            let _ = call!(s, unmap_input_resource(mapped), "unmap");
            self.release(slot);
            return Err(e);
        }
        self.work_tx
            .as_ref()
            .unwrap()
            .send(Work { slot, mapped })
            .map_err(|_| "nvenc output thread gone".to_string())
    }
}

impl Drop for Nvenc {
    fn drop(&mut self) {
        // Let the output thread drain every in-flight picture first.
        self.work_tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let s = self.s.clone();
        let fl = &s.api.fl;
        unsafe {
            for ev in self.events.drain(..) {
                if let Some(f) = fl.unregister_async_event {
                    let mut ep = zeroed::<EventParams>();
                    ep.version = EVENT_PARAMS_VER;
                    ep.completion_event = ev.0;
                    f(s.enc, &mut *ep);
                }
                let _ = CloseHandle(ev);
            }
            for b in self.bitstreams.drain(..) {
                if let Some(f) = fl.destroy_bitstream_buffer {
                    f(s.enc, b);
                }
            }
            for r in self.registered.drain(..) {
                if let Some(f) = fl.unregister_resource {
                    f(s.enc, r);
                }
            }
            if let Some(f) = fl.destroy_encoder {
                f(s.enc);
            }
        }
    }
}
