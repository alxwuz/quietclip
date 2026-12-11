//! Hand-written subset of `nvEncodeAPI.h` (NVENC API 13.0, vendor/nvEncodeAPI.h).
//!
//! Every struct keeps its full reserved padding so sizes match the C header exactly.
//! The `const` assertions at the bottom were generated from MSVC `sizeof`/`offsetof`
//! output for the same header; a layout mistake fails the build.

#![allow(non_camel_case_types, dead_code)]

use std::ffi::{c_char, c_void};
use std::mem::{offset_of, size_of};

use windows::core::GUID;

pub type Status = i32;
pub const NV_ENC_SUCCESS: Status = 0;

pub const API_MAJOR: u32 = 13;
pub const API_MINOR: u32 = 0;
pub const API_VERSION: u32 = API_MAJOR | (API_MINOR << 24);

const fn struct_version(v: u32) -> u32 {
    API_VERSION | (v << 16) | (0x7 << 28)
}
pub const CONFIG_VER: u32 = struct_version(9) | (1 << 31);
pub const INITIALIZE_PARAMS_VER: u32 = struct_version(7) | (1 << 31);
pub const PIC_PARAMS_VER: u32 = struct_version(7) | (1 << 31);
pub const LOCK_BITSTREAM_VER: u32 = struct_version(2) | (1 << 31);
pub const PRESET_CONFIG_VER: u32 = struct_version(5) | (1 << 31);
pub const REGISTER_RESOURCE_VER: u32 = struct_version(5);
pub const MAP_INPUT_RESOURCE_VER: u32 = struct_version(4);
pub const CREATE_BITSTREAM_BUFFER_VER: u32 = struct_version(1);
pub const EVENT_PARAMS_VER: u32 = struct_version(2);
pub const OPEN_SESSION_EX_PARAMS_VER: u32 = struct_version(1);
pub const FUNCTION_LIST_VER: u32 = struct_version(2);
pub const RC_PARAMS_VER: u32 = struct_version(1);

pub const INFINITE_GOPLENGTH: u32 = 0xffff_ffff;

// GUIDs
pub const CODEC_HEVC_GUID: GUID = GUID::from_u128(0x790cdc88_4522_4d7b_9425_bda9975f7603);
pub const CODEC_H264_GUID: GUID = GUID::from_u128(0x6bc82762_4e63_4ca4_aa85_1e50f321f6bf);
pub const HEVC_PROFILE_MAIN_GUID: GUID = GUID::from_u128(0xb514c39a_b55b_40fa_878f_f1253b4dfdec);
pub const PRESET_P1_GUID: GUID = GUID::from_u128(0xfc0a8d3e_45f8_4cf8_80c7_298871590ebf);

// enums (C enums are 32-bit)
pub const TUNING_HIGH_QUALITY: u32 = 1;
pub const RC_VBR: u32 = 1;
pub const MULTI_PASS_DISABLED: u32 = 0;
pub const DEVICE_TYPE_DIRECTX: u32 = 0;
pub const RESOURCE_TYPE_DIRECTX: u32 = 0;
pub const BUFFER_FORMAT_NV12: u32 = 1;
pub const BUFFER_USAGE_INPUT_IMAGE: u32 = 0;
pub const PIC_STRUCT_FRAME: u32 = 1;
pub const PIC_TYPE_I: u32 = 2;
pub const PIC_TYPE_IDR: u32 = 3;
pub const PIC_FLAG_FORCEIDR: u32 = 0x2;
pub const PIC_FLAG_OUTPUT_SPSPPS: u32 = 0x4;
pub const PIC_FLAG_EOS: u32 = 0x8;
pub const BIT_DEPTH_8: u32 = 1;

// VUI (Annex E)
pub const VUI_VIDEO_FORMAT_UNSPECIFIED: u32 = 5;
pub const VUI_BT709: u32 = 1;

// NV_ENC_CONFIG_HEVC bitfield word
pub const HEVC_REPEAT_SPSPPS: u32 = 1 << 7;
pub const HEVC_CHROMA_FORMAT_SHIFT: u32 = 9;
pub const HEVC_CHROMA_FORMAT_MASK: u32 = 0b11 << 9;

type Ptr = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Qp {
    pub inter_p: u32,
    pub inter_b: u32,
    pub intra: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RcParams {
    pub version: u32,
    pub rate_control_mode: u32,
    pub const_qp: Qp,
    pub average_bit_rate: u32,
    pub max_bit_rate: u32,
    pub vbv_buffer_size: u32,
    pub vbv_initial_delay: u32,
    /// enableMinQP:1 enableMaxQP:1 enableInitialRCQP:1 enableAQ:1 reserved:1 enableLookahead:1 ...
    pub flags: u32,
    pub min_qp: Qp,
    pub max_qp: Qp,
    pub initial_rc_qp: Qp,
    pub temporal_layer_idx_mask: u32,
    pub temporal_layer_qp: [u8; 8],
    pub target_quality: u8,
    pub target_quality_lsb: u8,
    pub lookahead_depth: u16,
    pub low_delay_key_frame_scale: u8,
    pub y_dc_qp_index_offset: i8,
    pub u_dc_qp_index_offset: i8,
    pub v_dc_qp_index_offset: i8,
    pub qp_map_mode: u32,
    pub multi_pass: u32,
    pub alpha_layer_bitrate_ratio: u32,
    pub cb_qp_index_offset: i8,
    pub cr_qp_index_offset: i8,
    pub reserved2: u16,
    pub lookahead_level: u32,
    pub view_bitrate_ratios: [u8; 7],
    pub reserved3: u8,
    pub reserved1: u32,
}
pub const RC_ENABLE_AQ: u32 = 1 << 3;
pub const RC_ENABLE_LOOKAHEAD: u32 = 1 << 5;
pub const RC_ENABLE_TEMPORAL_AQ: u32 = 1 << 8;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vui {
    pub overscan_info_present_flag: u32,
    pub overscan_info: u32,
    pub video_signal_type_present_flag: u32,
    pub video_format: u32,
    pub video_full_range_flag: u32,
    pub colour_description_present_flag: u32,
    pub colour_primaries: u32,
    pub transfer_characteristics: u32,
    pub colour_matrix: u32,
    pub chroma_sample_location_flag: u32,
    pub chroma_sample_location_top: u32,
    pub chroma_sample_location_bot: u32,
    pub bitstream_restriction_flag: u32,
    pub timing_info_present_flag: u32,
    pub num_unit_in_ticks: u32,
    pub time_scale: u32,
    pub reserved: [u32; 12],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ConfigHevc {
    pub level: u32,
    pub tier: u32,
    pub min_cu_size: u32,
    pub max_cu_size: u32,
    pub flags: u32,
    pub idr_period: u32,
    pub intra_refresh_period: u32,
    pub intra_refresh_cnt: u32,
    pub max_num_ref_frames_in_dpb: u32,
    pub ltr_num_frames: u32,
    pub vps_id: u32,
    pub sps_id: u32,
    pub pps_id: u32,
    pub slice_mode: u32,
    pub slice_mode_data: u32,
    pub max_temporal_layers_minus1: u32,
    pub vui: Vui,
    pub ltr_trust_mode: u32,
    pub use_bframes_as_ref: u32,
    pub num_ref_l0: u32,
    pub num_ref_l1: u32,
    pub tf_level: u32,
    pub disable_deblocking_filter_idc: u32,
    pub output_bit_depth: u32,
    pub input_bit_depth: u32,
    pub num_temporal_layers: u32,
    pub num_views: u32,
    pub reserved1: [u32; 208],
    pub reserved2: [Ptr; 64],
}

/// NV_ENC_CODEC_CONFIG: only the HEVC member is typed; `raw` fixes the union size (1792).
#[repr(C)]
#[derive(Clone, Copy)]
pub union CodecConfig {
    pub hevc: ConfigHevc,
    pub raw: [u64; 224],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Config {
    pub version: u32,
    pub profile_guid: GUID,
    pub gop_length: u32,
    pub frame_interval_p: i32,
    pub mono_chrome_encoding: u32,
    pub frame_field_mode: u32,
    pub mv_precision: u32,
    pub rc_params: RcParams,
    pub codec: CodecConfig,
    pub reserved: [u32; 278],
    pub reserved2: [Ptr; 64],
}

#[repr(C)]
pub struct PresetConfig {
    pub version: u32,
    pub reserved: u32,
    pub preset_cfg: Config,
    pub reserved1: [u32; 256],
    pub reserved2: [Ptr; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MeHintCounts {
    pub bits: u32,
    pub reserved1: [u32; 3],
}

#[repr(C)]
pub struct InitializeParams {
    pub version: u32,
    pub encode_guid: GUID,
    pub preset_guid: GUID,
    pub encode_width: u32,
    pub encode_height: u32,
    pub dar_width: u32,
    pub dar_height: u32,
    pub frame_rate_num: u32,
    pub frame_rate_den: u32,
    pub enable_encode_async: u32,
    pub enable_ptd: u32,
    pub flags: u32,
    pub priv_data_size: u32,
    pub reserved: u32,
    pub priv_data: Ptr,
    pub encode_config: *mut Config,
    pub max_encode_width: u32,
    pub max_encode_height: u32,
    pub max_me_hint_counts_per_block: [MeHintCounts; 2],
    pub tuning_info: u32,
    pub buffer_format: u32,
    pub num_state_buffers: u32,
    pub output_stats_level: u32,
    pub reserved1: [u32; 284],
    pub reserved2: [Ptr; 64],
}

#[repr(C)]
pub struct PicParams {
    pub version: u32,
    pub input_width: u32,
    pub input_height: u32,
    pub input_pitch: u32,
    pub encode_pic_flags: u32,
    pub frame_idx: u32,
    pub input_time_stamp: u64,
    pub input_duration: u64,
    pub input_buffer: Ptr,
    pub output_bitstream: Ptr,
    pub completion_event: Ptr,
    pub buffer_fmt: u32,
    pub picture_struct: u32,
    pub picture_type: u32,
    pub codec_pic_params: [u64; 193],
    pub me_hint_counts_per_block: [MeHintCounts; 2],
    pub me_external_hints: Ptr,
    pub reserved2: [u32; 7],
    pub reserved5: [Ptr; 2],
    pub qp_delta_map: Ptr,
    pub qp_delta_map_size: u32,
    pub reserved_bit_fields: u32,
    pub me_hint_ref_pic_dist: [u16; 2],
    pub reserved4: u32,
    pub alpha_buffer: Ptr,
    pub me_external_sb_hints: Ptr,
    pub me_sb_hints_count: u32,
    pub state_buffer_idx: u32,
    pub output_recon_buffer: Ptr,
    pub reserved3: [u32; 284],
    pub reserved6: [Ptr; 57],
}

#[repr(C)]
pub struct LockBitstream {
    pub version: u32,
    pub flags: u32,
    pub output_bitstream: Ptr,
    pub slice_offsets: *mut u32,
    pub frame_idx: u32,
    pub hw_encode_status: u32,
    pub num_slices: u32,
    pub bitstream_size_in_bytes: u32,
    pub output_time_stamp: u64,
    pub output_duration: u64,
    pub bitstream_buffer_ptr: Ptr,
    pub picture_type: u32,
    pub picture_struct: u32,
    pub frame_avg_qp: u32,
    pub frame_satd: u32,
    pub ltr_frame_idx: u32,
    pub ltr_frame_bitmap: u32,
    pub temporal_id: u32,
    pub intra_mb_count: u32,
    pub inter_mb_count: u32,
    pub average_mvx: i32,
    pub average_mvy: i32,
    pub alpha_layer_size_in_bytes: u32,
    pub output_stats_ptr_size: u32,
    pub reserved: u32,
    pub output_stats_ptr: Ptr,
    pub frame_idx_display: u32,
    pub reserved1: [u32; 219],
    pub reserved2: [Ptr; 63],
    pub reserved_internal: [u32; 8],
}

#[repr(C)]
pub struct RegisterResource {
    pub version: u32,
    pub resource_type: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub sub_resource_index: u32,
    pub resource_to_register: Ptr,
    pub registered_resource: Ptr,
    pub buffer_format: u32,
    pub buffer_usage: u32,
    pub p_input_fence_point: Ptr,
    pub chroma_offset: [u32; 2],
    pub chroma_offset_in: [u32; 2],
    pub reserved1: [u32; 244],
    pub reserved2: [Ptr; 61],
}

#[repr(C)]
pub struct MapInputResource {
    pub version: u32,
    pub sub_resource_index: u32,
    pub input_resource: Ptr,
    pub registered_resource: Ptr,
    pub mapped_resource: Ptr,
    pub mapped_buffer_fmt: u32,
    pub reserved1: [u32; 251],
    pub reserved2: [Ptr; 63],
}

#[repr(C)]
pub struct CreateBitstreamBuffer {
    pub version: u32,
    pub size: u32,
    pub memory_heap: u32,
    pub reserved: u32,
    pub bitstream_buffer: Ptr,
    pub bitstream_buffer_ptr: Ptr,
    pub reserved1: [u32; 58],
    pub reserved2: [Ptr; 64],
}

#[repr(C)]
pub struct EventParams {
    pub version: u32,
    pub reserved: u32,
    pub completion_event: Ptr,
    pub reserved1: [u32; 254],
    pub reserved2: [Ptr; 64],
}

#[repr(C)]
pub struct OpenSessionExParams {
    pub version: u32,
    pub device_type: u32,
    pub device: Ptr,
    pub reserved: Ptr,
    pub api_version: u32,
    pub reserved1: [u32; 253],
    pub reserved2: [Ptr; 64],
}

type Enc = Ptr;
type Fn1<A> = Option<unsafe extern "system" fn(Enc, A) -> Status>;

/// NV_ENCODE_API_FUNCTION_LIST. Unused entries are left as raw pointers.
#[repr(C)]
pub struct FunctionList {
    pub version: u32,
    pub reserved: u32,
    pub open_encode_session: Ptr,                // 0
    pub get_encode_guid_count: Ptr,              // 1
    pub get_encode_profile_guid_count: Ptr,      // 2
    pub get_encode_profile_guids: Ptr,           // 3
    pub get_encode_guids: Ptr,                   // 4
    pub get_input_format_count: Ptr,             // 5
    pub get_input_formats: Ptr,                  // 6
    pub get_encode_caps: Ptr,                    // 7
    pub get_encode_preset_count: Ptr,            // 8
    pub get_encode_preset_guids: Ptr,            // 9
    pub get_encode_preset_config: Ptr,           // 10
    pub initialize_encoder: Fn1<*mut InitializeParams>, // 11
    pub create_input_buffer: Ptr,                // 12
    pub destroy_input_buffer: Ptr,               // 13
    pub create_bitstream_buffer: Fn1<*mut CreateBitstreamBuffer>, // 14
    pub destroy_bitstream_buffer: Fn1<Ptr>,      // 15
    pub encode_picture: Fn1<*mut PicParams>,     // 16
    pub lock_bitstream: Fn1<*mut LockBitstream>, // 17
    pub unlock_bitstream: Fn1<Ptr>,              // 18
    pub lock_input_buffer: Ptr,                  // 19
    pub unlock_input_buffer: Ptr,                // 20
    pub get_encode_stats: Ptr,                   // 21
    pub get_sequence_params: Ptr,                // 22
    pub register_async_event: Fn1<*mut EventParams>,   // 23
    pub unregister_async_event: Fn1<*mut EventParams>, // 24
    pub map_input_resource: Fn1<*mut MapInputResource>, // 25
    pub unmap_input_resource: Fn1<Ptr>,          // 26
    pub destroy_encoder: Option<unsafe extern "system" fn(Enc) -> Status>, // 27
    pub invalidate_ref_frames: Ptr,              // 28
    pub open_encode_session_ex:
        Option<unsafe extern "system" fn(*mut OpenSessionExParams, *mut Enc) -> Status>, // 29
    pub register_resource: Fn1<*mut RegisterResource>, // 30
    pub unregister_resource: Fn1<Ptr>,           // 31
    pub reconfigure_encoder: Ptr,                // 32
    pub reserved1: Ptr,                          // 33
    pub create_mv_buffer: Ptr,                   // 34
    pub destroy_mv_buffer: Ptr,                  // 35
    pub run_motion_estimation_only: Ptr,         // 36
    pub get_last_error_string: Option<unsafe extern "system" fn(Enc) -> *const c_char>, // 37
    pub set_io_cuda_streams: Ptr,                // 38
    pub get_encode_preset_config_ex:
        Option<unsafe extern "system" fn(Enc, GUID, GUID, u32, *mut PresetConfig) -> Status>, // 39
    pub get_sequence_param_ex: Ptr,              // 40
    pub restore_encoder_state: Ptr,              // 41
    pub lookahead_picture: Ptr,                  // 42
    pub reserved2: [Ptr; 275],
}

pub type CreateInstanceFn = unsafe extern "system" fn(*mut FunctionList) -> Status;
pub type GetMaxSupportedVersionFn = unsafe extern "system" fn(*mut u32) -> Status;

/// All NVENC structs are plain data where all-zero is the documented "unset" value.
pub fn zeroed<T>() -> Box<T> {
    // Heap-allocated directly: several of these are multiple KB.
    let layout = std::alloc::Layout::new::<T>();
    unsafe {
        let p = std::alloc::alloc_zeroed(layout) as *mut T;
        if p.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        Box::from_raw(p)
    }
}

// ---- layout checks (values from MSVC sizeof/offsetof on vendor/nvEncodeAPI.h) ----
macro_rules! check {
    ($t:ty, $size:expr $(, $f:ident = $off:expr)*) => {
        const _: () = assert!(size_of::<$t>() == $size);
        $( const _: () = assert!(offset_of!($t, $f) == $off); )*
    };
}
check!(Qp, 12);
check!(RcParams, 128, average_bit_rate = 20, min_qp = 40, target_quality = 88, lookahead_depth = 90,
       qp_map_mode = 96, multi_pass = 100, lookahead_level = 112, reserved1 = 124);
check!(Vui, 112);
check!(ConfigHevc, 1560, idr_period = 20, max_temporal_layers_minus1 = 60, vui = 64, ltr_trust_mode = 176,
       output_bit_depth = 200, num_views = 212, reserved2 = 1048);
check!(CodecConfig, 1792);
check!(Config, 3584, profile_guid = 4, gop_length = 20, rc_params = 40, codec = 168, reserved = 1960,
       reserved2 = 3072);
check!(PresetConfig, 5128, preset_cfg = 8, reserved1 = 3592);
check!(MeHintCounts, 16);
check!(InitializeParams, 1800, encode_width = 36, enable_ptd = 64, priv_data_size = 72, priv_data = 80,
       encode_config = 88, max_encode_width = 96, max_me_hint_counts_per_block = 104, tuning_info = 136,
       output_stats_level = 148, reserved2 = 1288);
check!(PicParams, 3360, input_time_stamp = 24, input_buffer = 40, completion_event = 56, buffer_fmt = 64,
       picture_type = 72, codec_pic_params = 80, me_hint_counts_per_block = 1624, me_external_hints = 1656,
       qp_delta_map = 1712, alpha_buffer = 1736, output_recon_buffer = 1760, reserved6 = 2904);
check!(LockBitstream, 1544, output_bitstream = 8, bitstream_size_in_bytes = 36, output_time_stamp = 40,
       bitstream_buffer_ptr = 56, picture_type = 64, output_stats_ptr = 120, reserved2 = 1008,
       reserved_internal = 1512);
check!(RegisterResource, 1536, resource_to_register = 24, buffer_format = 40, p_input_fence_point = 48,
       chroma_offset = 56, reserved2 = 1048);
check!(MapInputResource, 1544, input_resource = 8, mapped_resource = 24, mapped_buffer_fmt = 32,
       reserved2 = 1040);
check!(CreateBitstreamBuffer, 776, bitstream_buffer = 16, reserved2 = 264);
check!(EventParams, 1544);
check!(OpenSessionExParams, 1552, device = 8, api_version = 24, reserved2 = 1040);
check!(FunctionList, 2552, get_encode_caps = 64, initialize_encoder = 96, encode_picture = 136,
       map_input_resource = 208, open_encode_session_ex = 240, get_last_error_string = 304,
       get_encode_preset_config_ex = 320, lookahead_picture = 344);
const _: () = assert!(CONFIG_VER == 4027121677 && INITIALIZE_PARAMS_VER == 4026990605);
const _: () = assert!(LOCK_BITSTREAM_VER == 4026662925 && PRESET_CONFIG_VER == 4026859533);
const _: () = assert!(REGISTER_RESOURCE_VER == 1879375885 && MAP_INPUT_RESOURCE_VER == 1879310349);
const _: () = assert!(FUNCTION_LIST_VER == 1879179277 && OPEN_SESSION_EX_PARAMS_VER == 1879113741);
