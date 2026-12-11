//! Monitor capture. Frames stay on the GPU.
//!
//! Primary: Windows.Graphics.Capture (frame-gen aware, MinUpdateInterval pacing).
//! Fallback: DXGI Desktop Duplication, used automatically when WGC can't start —
//! e.g. debloated Windows images that disable the "CaptureService" WGC depends on.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIDevice, IDXGIOutput,
    IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::System::Performance::QueryPerformanceFrequency;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{Interface, Result};

use crate::gpu::Gpu;
use crate::log;

pub struct Frame<'a> {
    pub texture: &'a ID3D11Texture2D,
    /// QPC time in 100 ns units (same clock for both backends and for WASAPI).
    pub pts: i64,
    /// Valid region of `texture` (a WGC pool texture can be larger after a resize).
    pub content: (u32, u32),
}

type OnFrame = Arc<dyn Fn(Frame) + Send + Sync>;
/// Called (from a capture thread) when capture can never recover on its own: the GPU
/// device was removed or the captured monitor went away. The owner rebuilds everything.
pub type OnFatal = Arc<dyn Fn(String) + Send + Sync>;

pub struct Capture {
    pub method: &'static str,
    /// The backend already limits delivery to the target fps, so the pipeline must not
    /// drop frames on (irregular) timestamp spacing as well.
    pub self_paced: bool,
    inner: Inner,
}

enum Inner {
    Wgc { session: GraphicsCaptureSession, pool: Direct3D11CaptureFramePool, token: i64, item: GraphicsCaptureItem, closed_token: i64 },
    Dxgi { stop: Arc<AtomicBool>, thread: Option<JoinHandle<()>> },
}

pub fn start(gpu: &Gpu, fps: u32, on_frame: impl Fn(Frame) + Send + Sync + 'static, fatal: OnFatal) -> Result<Capture> {
    let on_frame: OnFrame = Arc::new(on_frame);
    match start_wgc(gpu, fps, on_frame.clone(), fatal.clone()) {
        Ok((inner, paced)) => Ok(Capture { method: "Windows.Graphics.Capture", self_paced: paced, inner }),
        Err(e) => {
            log!("capture: WGC unavailable ({e}); falling back to DXGI Desktop Duplication");
            log!(
                "capture: note: an open desktop-duplication session costs ~14% FPS in GPU-bound games \
                 (measured, independent of capture rate). Enable the Windows 'CaptureService' for the \
                 low-overhead path; see README."
            );
            let inner = start_dxgi(gpu, fps, on_frame, fatal)?;
            Ok(Capture { method: "DXGI Desktop Duplication", self_paced: true, inner })
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        match &mut self.inner {
            Inner::Wgc { session, pool, token, item, closed_token } => {
                let _ = item.RemoveClosed(*closed_token);
                let _ = pool.RemoveFrameArrived(*token);
                let _ = session.Close();
                let _ = pool.Close();
            }
            Inner::Dxgi { stop, thread } => {
                stop.store(true, Ordering::Relaxed);
                if let Some(t) = thread.take() {
                    let _ = t.join();
                }
            }
        }
    }
}

// ---- Windows.Graphics.Capture ----------------------------------------------------

const WGC_FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const WGC_BUFFERS: i32 = 2;

/// IDirect3DDevice is agile (usable from any thread) but not marked Send in the bindings.
struct Agile(IDirect3DDevice);
unsafe impl Send for Agile {}
unsafe impl Sync for Agile {}
impl Agile {
    fn get(&self) -> &IDirect3DDevice {
        &self.0
    }
}

fn start_wgc(gpu: &Gpu, fps: u32, on_frame: OnFrame, fatal: OnFatal) -> Result<(Inner, bool)> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(gpu.monitor)? };
    let dxgi: IDXGIDevice = gpu.device.cast()?;
    let rt_device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
    let size = item.Size()?;

    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&rt_device, WGC_FORMAT, WGC_BUFFERS, size)?;
    let session = pool.CreateCaptureSession(&item)?;
    // Each may be unsupported on older builds; capture still works without them.
    if session.SetIsBorderRequired(false).is_err() {
        log!("capture: yellow border can't be disabled on this Windows build");
    }
    let _ = session.SetIsCursorCaptureEnabled(false);
    let interval = TimeSpan { duration: 10_000_000 / fps.max(1) as i64 };
    let paced = session.SetMinUpdateInterval(interval).is_ok();
    if !paced {
        log!("capture: MinUpdateInterval unsupported (needs 24H2); dropping extra frames in software");
    }

    let pool_size = Mutex::new(size);
    let rt_device = Agile(rt_device);
    let handler = TypedEventHandler::new(move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
        let pool = pool.ok()?;
        let frame = pool.TryGetNextFrame()?;
        let cs = frame.ContentSize()?;
        let pts = frame.SystemRelativeTime()?.duration;
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut ps = pool_size.lock().unwrap();
        let content = (cs.Width.min(ps.Width).max(0) as u32, cs.Height.min(ps.Height).max(0) as u32);
        on_frame(Frame { texture: &texture, pts, content });
        drop(texture);
        frame.Close()?;
        // Monitor resolution changed: resize the pool; following frames use the new size.
        if cs.Width != ps.Width || cs.Height != ps.Height {
            log!("capture: content size {}x{} -> recreating pool", cs.Width, cs.Height);
            pool.Recreate(rt_device.get(), WGC_FORMAT, WGC_BUFFERS, SizeInt32 { Width: cs.Width, Height: cs.Height })?;
            *ps = cs;
        }
        Ok(())
    });
    let token = pool.FrameArrived(&handler)?;
    // The monitor was disconnected (or the item otherwise died): capture is over for good.
    let closed_token = item.Closed(&TypedEventHandler::new(move |_, _| {
        fatal("captured monitor went away".into());
        Ok(())
    }))?;
    if let Err(e) = session.StartCapture() {
        let _ = item.RemoveClosed(closed_token);
        let _ = pool.RemoveFrameArrived(token);
        let _ = session.Close();
        let _ = pool.Close();
        return Err(e);
    }
    Ok((Inner::Wgc { session, pool, token, item, closed_token }, paced))
}

// ---- DXGI Desktop Duplication ------------------------------------------------------

struct DxgiCtx {
    monitor: windows::Win32::Graphics::Gdi::HMONITOR,
    device: ID3D11Device,
    output: IDXGIOutput,
    size: (u32, u32),
    interval: Duration,
    qpc_freq: i64,
}
unsafe impl Send for DxgiCtx {}

fn duplicate(ctx: &DxgiCtx) -> Result<IDXGIOutputDuplication> {
    unsafe {
        // Ask for 8-bit BGRA explicitly so HDR desktops don't hand us FP16 (v1 is SDR-only).
        if let Ok(o5) = ctx.output.cast::<IDXGIOutput5>() {
            if let Ok(d) = o5.DuplicateOutput1(&ctx.device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
                return Ok(d);
            }
        }
        ctx.output.cast::<IDXGIOutput1>()?.DuplicateOutput(&ctx.device)
    }
}

fn start_dxgi(gpu: &Gpu, fps: u32, on_frame: OnFrame, fatal: OnFatal) -> Result<Inner> {
    let mut freq = 0i64;
    unsafe { QueryPerformanceFrequency(&mut freq)? };
    let ctx = DxgiCtx {
        device: gpu.device.clone(),
        output: gpu.output.clone(),
        size: gpu.monitor_size,
        interval: Duration::from_nanos(1_000_000_000 / fps.max(1) as u64),
        qpc_freq: freq,
        monitor: gpu.monitor,
    };
    let first = duplicate(&ctx)?; // fail fast if neither backend works
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let first = SendDup(first);
    let thread = std::thread::Builder::new()
        .name("dxgi-capture".into())
        .spawn(move || dxgi_loop(ctx, first, stop2, on_frame, fatal))
        .map_err(|_| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
    Ok(Inner::Dxgi { stop, thread: Some(thread) })
}

struct SendDup(IDXGIOutputDuplication);
unsafe impl Send for SendDup {}

fn dxgi_loop(ctx: DxgiCtx, first: SendDup, stop: Arc<AtomicBool>, on_frame: OnFrame, fatal: OnFatal) {
    let mut dup = Some(first.0);
    let mut backoff = Duration::ZERO;
    let (mut acquired, mut pointer_only, mut timeouts, mut lost) = (0u64, 0u64, 0u64, 0u64);
    // On some systems duplication delivers nothing until the screen changes, so a screen
    // that is static from the start would leave the buffer empty. Seed it once via GDI.
    let mut seeded = false;
    let mut lost_at = Instant::now();
    let mut next_due = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let Some(d) = dup.as_ref() else {
            // Lost (mode change, fullscreen/flip transition, secure desktop, UAC). Usually
            // re-duplicating works immediately; back off only while it keeps failing.
            // A removed GPU device can never duplicate again: hand over to the owner.
            if let Err(r) = unsafe { ctx.device.GetDeviceRemovedReason() } {
                fatal(format!("GPU device lost ({r})"));
                break;
            }
            if !backoff.is_zero() {
                std::thread::sleep(backoff);
            }
            match duplicate(&ctx) {
                Ok(d) => {
                    // A mode change: the converter and encoder are sized for the old mode,
                    // so hand over for a full rebuild instead of failing frame after frame.
                    let mode = unsafe { d.GetDesc() }.ModeDesc;
                    if (mode.Width, mode.Height) != ctx.size {
                        fatal(format!(
                            "display resolution changed ({}x{} -> {}x{})",
                            ctx.size.0, ctx.size.1, mode.Width, mode.Height
                        ));
                        break;
                    }
                    let gap = lost_at.elapsed().as_millis();
                    if gap > 100 {
                        log!("capture: desktop duplication restored after {gap} ms");
                    }
                    dup = Some(d);
                    backoff = Duration::ZERO;
                }
                // Capped at 1 s so capture resumes within a second of a UAC prompt or
                // the lock screen closing.
                Err(_) => backoff = (backoff * 2).clamp(Duration::from_millis(50), Duration::from_secs(1)),
            }
            continue;
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        // Blocks until the desktop changes (or timeout), so a static screen costs ~nothing.
        match unsafe { d.AcquireNextFrame(250, &mut info, &mut res) } {
            Ok(()) => {
                acquired += 1;
                let acquired_at = Instant::now();
                // LastPresentTime == 0 means only the pointer moved; we don't capture the cursor.
                if info.LastPresentTime != 0 {
                    if let Some(tex) = res.as_ref().and_then(|r| r.cast::<ID3D11Texture2D>().ok()) {
                        let pts = (info.LastPresentTime as i128 * 10_000_000 / ctx.qpc_freq as i128) as i64;
                        on_frame(Frame { texture: &tex, pts, content: ctx.size });
                    }
                    // Fixed time grid: neither processing time nor the wait for the next
                    // compositor present accumulates into the interval. Resync after idle.
                    next_due += ctx.interval;
                    if next_due < acquired_at {
                        next_due = acquired_at + ctx.interval;
                    }
                } else {
                    pointer_only += 1;
                }
                drop(res);
                let _ = unsafe { d.ReleaseFrame() };
                // Pace at the source for every wake-up, pointer-only ones included, so a
                // 1000 Hz mouse can't spin this loop. Desktop updates arriving meanwhile
                // coalesce into the next acquired frame.
                if let Some(rest) = next_due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(rest);
                }
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                timeouts += 1;
                if !seeded && acquired == 0 {
                    seeded = true;
                    match gdi_snapshot(&ctx) {
                        Ok(tex) => {
                            on_frame(Frame { texture: &tex, pts: now_qpc_100ns(ctx.qpc_freq), content: ctx.size });
                            log!("capture: static screen at start, seeded with a GDI snapshot");
                        }
                        Err(e) => log!("capture: GDI snapshot failed: {e}"),
                    }
                }
            }
            Err(e) => {
                // ACCESS_LOST and INVALID_CALL are the normal ways a mode switch, fullscreen
                // transition or secure desktop shows up; anything else is worth a log line.
                if e.code() != DXGI_ERROR_ACCESS_LOST && e.code() != DXGI_ERROR_INVALID_CALL {
                    log!("capture: AcquireNextFrame: {e}");
                }
                lost += 1;
                lost_at = Instant::now();
                dup = None;
            }
        }
    }
    log!(
        "capture: dxgi stopped: acquired {acquired}, pointer-only {pointer_only}, timeouts {timeouts}, lost {lost}, thread cycles {}M",
        crate::pipeline::thread_cycles() / 1_000_000
    );
}

// ---- Synthetic source (developer testing only) -------------------------------------

/// GPU-generated frames (a box sweeping across a gradient-ish background) at `fps`.
/// Lets `--capture-test --synthetic` verify convert → encode → bitstream on machines
/// where no real capture backend can deliver frames (display off, remote session).
pub fn start_synthetic(gpu: &Gpu, fps: u32, on_frame: impl Fn(Frame) + Send + Sync + 'static) -> Result<Capture> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        ID3D11DeviceContext1,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows::Win32::System::Performance::QueryPerformanceCounter;

    let (w, h) = gpu.monitor_size;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    struct Ctx {
        tex: ID3D11Texture2D,
        rtv: windows::Win32::Graphics::Direct3D11::ID3D11RenderTargetView,
        ctx1: ID3D11DeviceContext1,
    }
    unsafe impl Send for Ctx {}
    let c = unsafe {
        let mut tex = None;
        gpu.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
        let tex = tex.unwrap();
        let mut rtv = None;
        gpu.device.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
        Ctx { tex, rtv: rtv.unwrap(), ctx1: gpu.context.cast()? }
    };
    let mut freq = 0i64;
    unsafe { QueryPerformanceFrequency(&mut freq)? };
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let interval = Duration::from_nanos(1_000_000_000 / fps.max(1) as u64);
    let thread = std::thread::spawn(move || {
        let c = c;
        let mut n = 0u32;
        let mut next = Instant::now();
        while !stop2.load(Ordering::Relaxed) {
            let t = n as f32 / 90.0;
            let bg = [0.15 + 0.1 * (t * 2.0).sin(), 0.2, 0.35 + 0.1 * (t * 3.0).cos(), 1.0];
            let x = ((n * 12) % (w - 200)) as i32;
            let y = (((n * 7) % (h - 200)) as i32).min(h as i32 - 200);
            unsafe {
                c.ctx1.ClearView(&c.rtv, &bg, None);
                c.ctx1.ClearView(&c.rtv, &[0.95, 0.8, 0.1, 1.0], Some(&[RECT { left: x, top: y, right: x + 200, bottom: y + 200 }]));
                let mut q = 0i64;
                let _ = QueryPerformanceCounter(&mut q);
                let pts = (q as i128 * 10_000_000 / freq as i128) as i64;
                on_frame(Frame { texture: &c.tex, pts, content: (w, h) });
            }
            n += 1;
            next += interval;
            if let Some(d) = next.checked_duration_since(Instant::now()) {
                std::thread::sleep(d);
            }
        }
    });
    Ok(Capture { method: "synthetic test pattern", self_paced: true, inner: Inner::Dxgi { stop, thread: Some(thread) } })
}

fn now_qpc_100ns(freq: i64) -> i64 {
    let mut q = 0i64;
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut q);
    }
    (q as i128 * 10_000_000 / freq.max(1) as i128) as i64
}

/// One CPU screenshot of the captured monitor, uploaded as a BGRA texture. Used once, when
/// duplication has delivered nothing (static screen) so the buffer isn't empty.
fn gdi_snapshot(ctx: &DxgiCtx) -> Result<ID3D11Texture2D> {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows::Win32::Graphics::Gdi::*;
    let (w, h) = ctx.size;
    unsafe {
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(ctx.monitor, &mut mi).as_bool() {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let result = (|| {
            let dib = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old = SelectObject(mem, dib.into());
            let blt = BitBlt(mem, 0, 0, w as i32, h as i32, Some(screen), mi.rcMonitor.left, mi.rcMonitor.top, SRCCOPY);
            SelectObject(mem, old);
            let tex = blt.and_then(|_| {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let init = D3D11_SUBRESOURCE_DATA { pSysMem: bits, SysMemPitch: w * 4, SysMemSlicePitch: 0 };
                let mut t = None;
                ctx.device.CreateTexture2D(&desc, Some(&init), Some(&mut t))?;
                Ok(t.unwrap())
            });
            let _ = DeleteObject(dib.into());
            tex
        })();
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        result
    }
}
