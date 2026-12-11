//! D3D11 device selection and the fixed-function BGRA→NV12 (+ downscale) converter.

use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput, IDXGIOutput6};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::core::{Interface, Result};

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub monitor: HMONITOR,
    /// The DXGI output for `monitor` (used by the Desktop Duplication fallback).
    pub output: IDXGIOutput,
    pub monitor_size: (u32, u32),
    pub adapter_name: String,
    /// Windows HDR is on for this monitor (v1 captures SDR only; colors may look off).
    pub hdr: bool,
}

/// A desktop monitor as QuietClip numbers them: 0 = primary, then DXGI order.
#[derive(Clone)]
struct Output {
    adapter: IDXGIAdapter1,
    output: IDXGIOutput,
    monitor: HMONITOR,
    rect: RECT,
    adapter_name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MonitorInfo {
    pub size: (u32, u32),
    pub primary: bool,
}

fn outputs() -> Result<Vec<Output>> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut outputs = Vec::new();
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let name = adapter
                .GetDesc1()
                .map(|d| String::from_utf16_lossy(&d.Description).trim_end_matches('\0').to_string())
                .unwrap_or_default();
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                if let Ok(desc) = output.GetDesc() {
                    if desc.AttachedToDesktop.as_bool() {
                        outputs.push(Output {
                            adapter: adapter.clone(),
                            output: output.clone(),
                            monitor: desc.Monitor,
                            rect: desc.DesktopCoordinates,
                            adapter_name: name.clone(),
                        });
                    }
                }
                o += 1;
            }
            a += 1;
        }
        // Primary monitor (origin at 0,0) first.
        outputs.sort_by_key(|o| !(o.rect.left == 0 && o.rect.top == 0));
        Ok(outputs)
    }
}

fn size_of_rect(r: &RECT) -> (u32, u32) {
    ((r.right - r.left) as u32, (r.bottom - r.top) as u32)
}

/// Monitors in QuietClip's numbering (for the tray menu and display-change checks).
pub fn monitors() -> Vec<MonitorInfo> {
    outputs()
        .unwrap_or_default()
        .iter()
        .map(|o| MonitorInfo { size: size_of_rect(&o.rect), primary: o.rect.left == 0 && o.rect.top == 0 })
        .collect()
}

/// The monitor that `open(index)` would pick (falls back to the primary).
pub fn resolve_monitor(index: u32) -> Option<MonitorInfo> {
    let m = monitors();
    m.get(index as usize).or(m.first()).cloned()
}

fn is_hdr(output: &IDXGIOutput) -> bool {
    unsafe {
        output
            .cast::<IDXGIOutput6>()
            .and_then(|o| o.GetDesc1())
            .map(|d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
            .unwrap_or(false)
    }
}

/// Pick the monitor by index (0 = primary, then DXGI enumeration order) and create the
/// device on the adapter that drives it, so captured frames never cross adapters.
pub fn open(monitor_index: u32) -> Result<Gpu> {
    unsafe {
        let all = outputs()?;
        let o = all
            .get(monitor_index as usize)
            .or(all.first())
            .cloned()
            .ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;

        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(
            &o.adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            // One tiny blit per frame: driver worker threads would cost more than they save.
            D3D11_CREATE_DEVICE_BGRA_SUPPORT
                | D3D11_CREATE_DEVICE_VIDEO_SUPPORT
                | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device = device.unwrap();
        let context = context.unwrap();
        // Capture callbacks and the encoder touch the device from different threads.
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        // The game always wins on the GPU too (-7 = lowest).
        let _ = device.cast::<IDXGIDevice>()?.SetGPUThreadPriority(-7);

        let hdr = is_hdr(&o.output);
        Ok(Gpu {
            device,
            context,
            monitor: o.monitor,
            monitor_size: size_of_rect(&o.rect),
            output: o.output,
            adapter_name: o.adapter_name,
            hdr,
        })
    }
}

/// Output size: cap the height at `max_height` (0 = native), keep aspect, never upscale,
/// and keep both dimensions even (NV12 requirement).
pub fn output_size(src: (u32, u32), max_height: u32) -> (u32, u32) {
    let (w, h) = src;
    let (w, h) = if max_height != 0 && h > max_height {
        ((w as u64 * max_height as u64 / h as u64) as u32, max_height)
    } else {
        (w, h)
    };
    (w & !1, h & !1)
}

pub fn create_nv12_textures(device: &ID3D11Device, size: (u32, u32), n: usize) -> Result<Vec<ID3D11Texture2D>> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.0,
        Height: size.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    (0..n)
        .map(|_| unsafe {
            let mut t = None;
            device.CreateTexture2D(&desc, None, Some(&mut t))?;
            Ok(t.unwrap())
        })
        .collect()
}

/// ID3D11VideoProcessor: fixed-function color conversion + scaling, no shaders.
pub struct Converter {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext1,
    venum: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    out_views: Vec<ID3D11VideoProcessorOutputView>,
    /// WGC reuses a couple of pool textures, so input views are cached by texture pointer.
    in_views: Vec<(usize, ID3D11VideoProcessorInputView)>,
    last_src_rect: (u32, u32),
}

impl Converter {
    pub fn new(gpu: &Gpu, src: (u32, u32), dst: (u32, u32), fps: u32, outputs: &[ID3D11Texture2D]) -> Result<Self> {
        unsafe {
            let vdev: ID3D11VideoDevice = gpu.device.cast()?;
            let vctx: ID3D11VideoContext1 = gpu.context.cast()?;
            let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: src.0,
                InputHeight: src.1,
                OutputFrameRate: rate,
                OutputWidth: dst.0,
                OutputHeight: dst.1,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let venum = vdev.CreateVideoProcessorEnumerator(&content)?;
            let vp = vdev.CreateVideoProcessor(&venum, 0)?;

            vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            // sRGB desktop in, BT.709 limited-range YUV out (matches the VUI we signal).
            vctx.VideoProcessorSetStreamColorSpace1(&vp, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            vctx.VideoProcessorSetOutputColorSpace1(&vp, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            let full = RECT { left: 0, top: 0, right: dst.0 as i32, bottom: dst.1 as i32 };
            vctx.VideoProcessorSetOutputTargetRect(&vp, true, Some(&full));
            vctx.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&full));

            let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let out_views = outputs
                .iter()
                .map(|t| {
                    let mut v = None;
                    vdev.CreateVideoProcessorOutputView(t, &venum, &ovd, Some(&mut v))?;
                    Ok(v.unwrap())
                })
                .collect::<Result<Vec<_>>>()?;

            Ok(Self { vdev, vctx, venum, vp, out_views, in_views: Vec::new(), last_src_rect: (0, 0) })
        }
    }

    fn input_view(&mut self, tex: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorInputView> {
        let key = tex.as_raw() as usize;
        if let Some((_, v)) = self.in_views.iter().find(|(k, _)| *k == key) {
            return Ok(v.clone());
        }
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
            },
        };
        let mut v = None;
        unsafe { self.vdev.CreateVideoProcessorInputView(tex, &self.venum, &desc, Some(&mut v))? };
        let v = v.unwrap();
        if self.in_views.len() >= 8 {
            self.in_views.remove(0); // pool was recreated; drop stale views
        }
        self.in_views.push((key, v.clone()));
        Ok(v)
    }

    /// Convert `src` (its top-left `content` region) into output texture `slot`.
    pub fn blt(&mut self, src: &ID3D11Texture2D, content: (u32, u32), slot: usize) -> Result<()> {
        let input = self.input_view(src)?;
        unsafe {
            if content != self.last_src_rect {
                let r = RECT { left: 0, top: 0, right: content.0 as i32, bottom: content.1 as i32 };
                self.vctx.VideoProcessorSetStreamSourceRect(&self.vp, 0, true, Some(&r));
                self.last_src_rect = content;
            }
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(input)),
                ..Default::default()
            };
            let streams = [stream];
            let r = self.vctx.VideoProcessorBlt(&self.vp, &self.out_views[slot], 0, &streams);
            let [mut stream] = streams;
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            r
        }
    }
}

#[cfg(test)]
mod tests {
    use super::output_size;

    #[test]
    fn output_size_caps_and_keeps_even() {
        assert_eq!(output_size((1920, 1080), 1080), (1920, 1080));
        assert_eq!(output_size((2560, 1440), 1080), (1920, 1080));
        assert_eq!(output_size((3440, 1440), 1080), (2580, 1080));
        assert_eq!(output_size((1280, 720), 1080), (1280, 720)); // never upscale
        assert_eq!(output_size((1921, 1081), 0), (1920, 1080));
    }
}
