//! Deterministic GPU load for the M5 benchmark gate (not shipped in releases).
//!
//!   gpuload [--seconds 12] [--warmup 2] [--iters 2048] [--out result.txt]
//!
//! Opens a 1280x720 window, renders a fixed fractal workload uncapped (no vsync,
//! tearing allowed) and measures its own frame times. The workload depends only on the
//! frame index, so every run renders exactly the same frames. Writes one line:
//!   fps=<average> p1low=<fps at the 99th-percentile frame time> frames=<n>

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCSTR, s, w};

const W: u32 = 1280;
const H: u32 = 720;

const SHADER: &str = r#"
cbuffer C : register(b0) { float frame; float iters; float2 pad; };
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 p = float2((id << 1) & 2, id & 2);
    return float4(p * float2(2, -2) + float2(-1, 1), 0, 1);
}
float4 ps(float4 pos : SV_Position) : SV_Target {
    // Fixed work per pixel (no early exit), animated by the frame index only, so every
    // run renders identical frames at identical cost.
    float t = frame * (1.0 / 240.0);
    float3 a = float3(pos.xy * 0.0013, t);
    [loop] for (float i = 0; i < iters; i++) {
        a = frac(a.yzx * 1.37 + sin(a * 3.1 + i * 0.013));
    }
    return float4(a, 1);
}
"#;

extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn compile(entry: PCSTR, target: PCSTR) -> ID3DBlob {
    unsafe {
        let mut code = None;
        let mut err = None;
        let r = D3DCompile(SHADER.as_ptr() as _, SHADER.len(), PCSTR::null(), None, None, entry, target, 0, 0, &mut code, Some(&mut err));
        if r.is_err() {
            let msg = err.map(|e| String::from_utf8_lossy(std::slice::from_raw_parts(e.GetBufferPointer() as *const u8, e.GetBufferSize())).into_owned());
            panic!("shader compile failed: {r:?} {msg:?}");
        }
        code.unwrap()
    }
}

fn bytes(b: &ID3DBlob) -> &[u8] {
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }
}

fn arg<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let seconds: f64 = arg(&args, "--seconds", 12.0);
    let warmup: f64 = arg(&args, "--warmup", 2.0);
    let iters: f32 = arg(&args, "--iters", 2048.0);
    let out: String = arg(&args, "--out", String::new());

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let class = w!("QuietClipGpuLoad");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() });
        let mut r = RECT { left: 0, top: 0, right: W as i32, bottom: H as i32 };
        let _ = AdjustWindowRect(&mut r, WS_OVERLAPPEDWINDOW, false);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST, class, w!("QuietClip GPU benchmark"), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            40, 40, r.right - r.left, r.bottom - r.top, None, None, Some(hinst.into()), None,
        )
        .unwrap();

        let (mut device, mut ctx) = (None, None);
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx)).unwrap();
        let (device, ctx): (ID3D11Device, ID3D11DeviceContext) = (device.unwrap(), ctx.unwrap());
        let factory: IDXGIFactory5 = CreateDXGIFactory1().unwrap();
        let mut tearing = BOOL(0);
        let _ = factory.CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, &mut tearing as *mut _ as _, 4);
        let tearing = tearing.as_bool();
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: W,
            Height: H,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Flags: if tearing { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32 } else { 0 },
            ..Default::default()
        };
        let swap = factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None).unwrap();
        let back: ID3D11Texture2D = swap.GetBuffer(0).unwrap();
        let mut rtv = None;
        device.CreateRenderTargetView(&back, None, Some(&mut rtv)).unwrap();

        let (vsb, psb) = (compile(s!("vs"), s!("vs_5_0")), compile(s!("ps"), s!("ps_5_0")));
        let (mut vs, mut ps) = (None, None);
        device.CreateVertexShader(bytes(&vsb), None, Some(&mut vs)).unwrap();
        device.CreatePixelShader(bytes(&psb), None, Some(&mut ps)).unwrap();
        let cb_desc = D3D11_BUFFER_DESC { ByteWidth: 16, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
        let mut cb = None;
        device.CreateBuffer(&cb_desc, None, Some(&mut cb)).unwrap();

        ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.VSSetShader(vs.as_ref(), None);
        ctx.PSSetShader(ps.as_ref(), None);
        ctx.PSSetConstantBuffers(0, Some(&[cb.clone()]));
        ctx.OMSetRenderTargets(Some(&[rtv.clone()]), None);
        ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: W as f32, Height: H as f32, MaxDepth: 1.0, ..Default::default() }]));

        let start = Instant::now();
        let mut last = start;
        let mut times: Vec<f64> = Vec::with_capacity(100_000);
        let mut frame = 0u32;
        let present_flags = if tearing { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) };
        while start.elapsed() < Duration::from_secs_f64(seconds) {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let data = [frame as f32, iters, 0.0, 0.0];
            ctx.UpdateSubresource(cb.as_ref().unwrap(), 0, None, data.as_ptr() as _, 0, 0);
            // Flip-model Present unbinds the back buffer; rebind every frame.
            ctx.OMSetRenderTargets(Some(&[rtv.clone()]), None);
            ctx.Draw(3, 0);
            let _ = swap.Present(0, present_flags);
            let now = Instant::now();
            if now.duration_since(start).as_secs_f64() >= warmup {
                times.push(now.duration_since(last).as_secs_f64());
            }
            last = now;
            frame += 1;
        }
        let _ = DestroyWindow(hwnd);

        let n = times.len().max(1);
        let total: f64 = times.iter().sum();
        let mut sorted = times.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let p99 = sorted.get((n as f64 * 0.99) as usize).copied().unwrap_or(0.0).max(1e-9);
        let line = format!("fps={:.3} p1low={:.3} frames={} tearing={}", n as f64 / total.max(1e-9), 1.0 / p99, n, tearing);
        println!("{line}");
        if !out.is_empty() {
            let _ = std::fs::write(&out, &line);
        }
    }
}
