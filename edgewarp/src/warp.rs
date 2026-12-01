//! The compositor: capture the virtual desktop (Windows.Graphics.Capture), warp it with a per-axis lookup table
//! in a pixel shader, and show it fullscreen on the TV.

use crate::config::Config;
use crate::display;
use crate::lut;
use crate::server::{self, Shared, Status};
use crate::util::*;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{s, w, Interface, PCSTR, PCWSTR};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::Fxc::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const HLSL: &str = r#"
Texture2D<float4> src : register(t0);
Texture2D<float> lutX : register(t1);
Texture2D<float> lutY : register(t2);
SamplerState smp : register(s0);
cbuffer C : register(b0) { float2 srcSize; float2 invSrc; float2 offs; int filt; int overlay; };

float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
}

// 9-tap Catmull-Rom using bilinear taps (sharper than plain bilinear when magnifying).
float4 catmull(float2 uv) {
    float2 p = uv * srcSize;
    float2 t1 = floor(p - 0.5) + 0.5;
    float2 f = p - t1;
    float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    float2 w3 = f * f * (-0.5 + 0.5 * f);
    float2 w12 = w1 + w2;
    float2 t12 = (t1 + w2 / w12) * invSrc;
    float2 t0 = (t1 - 1.0) * invSrc;
    float2 t3 = (t1 + 2.0) * invSrc;
    float4 r = 0;
    r += src.SampleLevel(smp, float2(t0.x,  t0.y),  0) * w0.x  * w0.y;
    r += src.SampleLevel(smp, float2(t12.x, t0.y),  0) * w12.x * w0.y;
    r += src.SampleLevel(smp, float2(t3.x,  t0.y),  0) * w3.x  * w0.y;
    r += src.SampleLevel(smp, float2(t0.x,  t12.y), 0) * w0.x  * w12.y;
    r += src.SampleLevel(smp, float2(t12.x, t12.y), 0) * w12.x * w12.y;
    r += src.SampleLevel(smp, float2(t3.x,  t12.y), 0) * w3.x  * w12.y;
    r += src.SampleLevel(smp, float2(t0.x,  t3.y),  0) * w0.x  * w3.y;
    r += src.SampleLevel(smp, float2(t12.x, t3.y),  0) * w12.x * w3.y;
    r += src.SampleLevel(smp, float2(t3.x,  t3.y),  0) * w3.x  * w3.y;
    return r;
}

float3 heat(float x) {
    float3 a = float3(0.15, 0.55, 1.0), b = float3(0.2, 0.85, 0.4), c = float3(1.0, 0.8, 0.2), d = float3(1.0, 0.25, 0.2);
    return x < 0.33 ? lerp(a, b, x / 0.33) : (x < 0.66 ? lerp(b, c, (x - 0.33) / 0.33) : lerp(c, d, (x - 0.66) / 0.34));
}

float4 ps(float4 pos : SV_Position) : SV_Target {
    int2 p = int2(pos.xy);
    float2 v = float2(lutX.Load(int3(p.x, 0, 0)), lutY.Load(int3(p.y, 0, 0)));
    float2 uv = (v + offs) * invSrc;
    float3 c = (filt == 1 ? catmull(uv) : src.SampleLevel(smp, uv, 0)).rgb;
    if (overlay == 1) {
        uint W, H, L, W2, H2, L2;
        lutX.GetDimensions(0, W, H, L);
        lutY.GetDimensions(0, W2, H2, L2);
        int x1 = min(p.x + 1, (int)W - 1), y1 = min(p.y + 1, (int)W2 - 1);
        float mx = 1.0 / max(lutX.Load(int3(x1, 0, 0)) - lutX.Load(int3(x1 - 1, 0, 0)), 1e-4);
        float my = 1.0 / max(lutY.Load(int3(y1, 0, 0)) - lutY.Load(int3(y1 - 1, 0, 0)), 1e-4);
        float m = sqrt(mx * my);
        c = lerp(c, heat(saturate((m - 1.0) / 1.5)), 0.4);
        float k = (m - 1.0) / 0.1;
        float l = abs(frac(k + 0.5) - 0.5) / max(fwidth(k), 1e-4);
        c = lerp(c, float3(1, 1, 1), (1.0 - saturate(l)) * 0.8 * step(0.02, m - 1.0));
    } else if (overlay == 2) {
        float2 k = v / 100.0;
        float2 l = abs(frac(k + 0.5) - 0.5) / max(fwidth(k), 1e-4);
        c = lerp(c, float3(0.3, 0.9, 1.0), (1.0 - saturate(min(l.x, l.y))) * 0.7);
    }
    return float4(saturate(c), 1);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Consts {
    src_size: [f32; 2],
    inv_src: [f32; 2],
    offs: [f32; 2],
    filt: i32,
    overlay: i32,
}

fn compile(entry: PCSTR, target: PCSTR) -> R<Vec<u8>> {
    let mut code: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let r = unsafe {
        D3DCompile(HLSL.as_ptr() as *const c_void, HLSL.len(), s!("edgewarp.hlsl"), None, None, entry, target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &mut code, Some(&mut err))
    };
    if let Err(e) = r {
        let msg = err
            .map(|b| unsafe { String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())).to_string() })
            .unwrap_or_default();
        return Err(format!("shader compile failed: {e} {msg}"));
    }
    let b = code.ctx("no shader code")?;
    Ok(unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }.to_vec())
}

pub struct Gpu {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
}

fn create_device(adapter: &IDXGIAdapter1) -> R<Gpu> {
    let mut device = None;
    let mut ctx = None;
    unsafe {
        D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]), D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx))
    }
    .ctx("D3D11CreateDevice")?;
    Ok(Gpu { device: device.ctx("no device")?, ctx: ctx.ctx("no context")? })
}

/// The adapter that drives a given \\.\DISPLAYn output (falls back to the first adapter).
fn adapter_for(factory: &IDXGIFactory1, gdi: &str) -> R<IDXGIAdapter1> {
    let mut first = None;
    for i in 0.. {
        let Ok(a) = (unsafe { factory.EnumAdapters1(i) }) else { break };
        if first.is_none() {
            first = Some(a.clone());
        }
        for j in 0.. {
            let Ok(o) = (unsafe { a.EnumOutputs(j) }) else { break };
            if let Ok(d) = unsafe { o.GetDesc() } {
                if from_wide(&d.DeviceName).eq_ignore_ascii_case(gdi) {
                    return Ok(a);
                }
            }
        }
    }
    first.ctx("no GPU found")
}

pub fn monitor_by_name(gdi: &str) -> R<(HMONITOR, RECT)> {
    struct Find {
        name: String,
        found: Option<(HMONITOR, RECT)>,
    }
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let f = &mut *(lp.0 as *mut Find);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(h, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool()
            && from_wide(&mi.szDevice).eq_ignore_ascii_case(&f.name)
        {
            f.found = Some((h, mi.monitorInfo.rcMonitor));
            return FALSE;
        }
        TRUE
    }
    let mut f = Find { name: gdi.to_string(), found: None };
    unsafe {
        let _ = EnumDisplayMonitors(HDC::default(), None, Some(cb), LPARAM(&mut f as *mut Find as isize));
    }
    f.found.ctx(&format!("monitor {gdi} not found"))
}

// ---------------------------------------------------------------- warp renderer

pub struct Warp {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    smp: ID3D11SamplerState,
    cb: ID3D11Buffer,
    lutx: ID3D11ShaderResourceView,
    luty: ID3D11ShaderResourceView,
    src: Option<(ID3D11Texture2D, ID3D11ShaderResourceView, u32, u32)>,
    pub out_w: u32,
    pub out_h: u32,
    pub filter: i32,
    pub overlay: i32,
    pub offs: [f32; 2],
}

fn lut_texture(dev: &ID3D11Device, data: &[f32]) -> R<ID3D11ShaderResourceView> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: data.len() as u32,
        Height: 1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R32_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr() as *const c_void, SysMemPitch: (data.len() * 4) as u32, SysMemSlicePitch: 0 };
    let mut tex = None;
    unsafe { dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex)) }.ctx("LUT texture")?;
    let mut srv = None;
    unsafe { dev.CreateShaderResourceView(&tex.ctx("LUT texture")?, None, Some(&mut srv)) }.ctx("LUT view")?;
    srv.ctx("LUT view")
}

impl Warp {
    pub fn new(gpu: &Gpu, lx: &[f32], ly: &[f32], filter: i32) -> R<Warp> {
        let dev = &gpu.device;
        let vsb = compile(s!("vs"), s!("vs_5_0"))?;
        let psb = compile(s!("ps"), s!("ps_5_0"))?;
        let mut vs = None;
        let mut ps = None;
        unsafe {
            dev.CreateVertexShader(&vsb, None, Some(&mut vs)).ctx("vertex shader")?;
            dev.CreatePixelShader(&psb, None, Some(&mut ps)).ctx("pixel shader")?;
        }
        let sd = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut smp = None;
        unsafe { dev.CreateSamplerState(&sd, Some(&mut smp)) }.ctx("sampler")?;
        let bd = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<Consts>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let mut cb = None;
        unsafe { dev.CreateBuffer(&bd, None, Some(&mut cb)) }.ctx("constant buffer")?;
        Ok(Warp {
            vs: vs.ctx("vs")?,
            ps: ps.ctx("ps")?,
            smp: smp.ctx("sampler")?,
            cb: cb.ctx("cb")?,
            lutx: lut_texture(dev, lx)?,
            luty: lut_texture(dev, ly)?,
            src: None,
            out_w: lx.len() as u32,
            out_h: ly.len() as u32,
            filter,
            overlay: 0,
            offs: [0.0, 0.0],
        })
    }

    pub fn set_luts(&mut self, gpu: &Gpu, lx: &[f32], ly: &[f32]) -> R<()> {
        self.lutx = lut_texture(&gpu.device, lx)?;
        self.luty = lut_texture(&gpu.device, ly)?;
        self.out_w = lx.len() as u32;
        self.out_h = ly.len() as u32;
        Ok(())
    }

    pub fn has_source(&self) -> bool {
        self.src.is_some()
    }

    pub fn drop_source(&mut self) {
        self.src = None;
    }

    /// Copy the visible part of a captured texture into our own shader-readable texture.
    pub fn take(&mut self, gpu: &Gpu, tex: &ID3D11Texture2D, w: u32, h: u32) -> R<()> {
        let need_new = !matches!(&self.src, Some((_, _, sw, sh)) if *sw == w && *sh == h);
        if need_new {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { tex.GetDesc(&mut d) };
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: d.Format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let mut t = None;
            unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut t)) }.ctx("source texture")?;
            let t = t.ctx("source texture")?;
            let mut v = None;
            unsafe { gpu.device.CreateShaderResourceView(&t, None, Some(&mut v)) }.ctx("source view")?;
            self.src = Some((t, v.ctx("source view")?, w, h));
            log(&format!("source is {w}x{h} ({:?})", d.Format));
        }
        let (dst, _, _, _) = self.src.as_ref().unwrap();
        let bx = D3D11_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
        unsafe { gpu.ctx.CopySubresourceRegion(dst, 0, 0, 0, 0, tex, 0, Some(&bx)) };
        Ok(())
    }

    pub fn draw(&self, gpu: &Gpu, rtv: &ID3D11RenderTargetView) {
        let Some((_, srv, w, h)) = &self.src else { return };
        let c = Consts {
            src_size: [*w as f32, *h as f32],
            inv_src: [1.0 / *w as f32, 1.0 / *h as f32],
            offs: self.offs,
            filt: self.filter,
            overlay: self.overlay,
        };
        let ctx = &gpu.ctx;
        unsafe {
            ctx.UpdateSubresource(&self.cb, 0, None, &c as *const Consts as *const c_void, 0, 0);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(&self.ps, None);
            ctx.PSSetShaderResources(0, Some(&[Some(srv.clone()), Some(self.lutx.clone()), Some(self.luty.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(self.smp.clone())]));
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.out_w as f32,
                Height: self.out_h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            ctx.Draw(3, 0);
        }
    }
}

// ---------------------------------------------------------------- capture

struct Capture {
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    _session: GraphicsCaptureSession,
    dev: IDirect3DDevice,
    size: SizeInt32,
    event: HANDLE,
}

impl Capture {
    fn new(gpu: &Gpu, mon: HMONITOR) -> R<Capture> {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ctx("capture interop")?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(mon) }.ctx("capture item for monitor")?;
        let dxgi: IDXGIDevice = gpu.device.cast().ctx("IDXGIDevice")?;
        let insp = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }.ctx("WinRT D3D device")?;
        let dev: IDirect3DDevice = insp.cast().ctx("IDirect3DDevice")?;
        let size = item.Size().ctx("capture size")?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&dev, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size).ctx("frame pool")?;
        let event = unsafe { CreateEventW(None, false, false, None) }.ctx("event")?;
        let ev = event.0 as usize;
        pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            unsafe {
                let _ = SetEvent(HANDLE(ev as *mut c_void));
            }
            Ok(())
        }))
        .ctx("FrameArrived")?;
        let session = pool.CreateCaptureSession(&item).ctx("capture session")?;
        let _ = session.SetIsCursorCaptureEnabled(true);
        if let Err(e) = session.SetIsBorderRequired(false) {
            log(&format!("note: could not disable capture border: {e}"));
        }
        session.StartCapture().ctx("StartCapture")?;
        Ok(Capture { _item: item, pool, _session: session, dev, size, event })
    }

    /// Newest available frame (older queued frames are dropped).
    fn latest(&mut self) -> Option<Direct3D11CaptureFrame> {
        let mut last = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            last = Some(f);
        }
        if let Some(f) = &last {
            if let Ok(cs) = f.ContentSize() {
                if cs != self.size && cs.Width > 0 && cs.Height > 0 {
                    self.size = cs;
                    let _ = self.pool.Recreate(&self.dev, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, cs);
                }
            }
        }
        last
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self._session.Close();
        let _ = self.pool.Close();
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

fn frame_texture(f: &Direct3D11CaptureFrame) -> R<(ID3D11Texture2D, u32, u32)> {
    let surf = f.Surface().ctx("frame surface")?;
    let access: IDirect3DDxgiInterfaceAccess = surf.cast().ctx("surface access")?;
    let tex: ID3D11Texture2D = unsafe { access.GetInterface() }.ctx("frame texture")?;
    let cs = f.ContentSize().ctx("content size")?;
    let mut d = D3D11_TEXTURE2D_DESC::default();
    unsafe { tex.GetDesc(&mut d) };
    let w = (cs.Width.max(1) as u32).min(d.Width);
    let h = (cs.Height.max(1) as u32).min(d.Height);
    Ok((tex, w, h))
}

// ---------------------------------------------------------------- window + housekeeping

static QUIT: AtomicBool = AtomicBool::new(false);
static SHOT: AtomicBool = AtomicBool::new(false);
const HOTKEY_EXIT: i32 = 1;
const HOTKEY_SHOT: i32 = 2;
pub const WINDOW_CLASS: PCWSTR = w!("EdgeWarpWnd");

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_HOTKEY if wp.0 as i32 == HOTKEY_SHOT => {
            SHOT.store(true, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_HOTKEY | WM_CLOSE => {
            QUIT.store(true, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(3), // MA_NOACTIVATE
        WM_SETCURSOR => {
            SetCursor(None);
            LRESULT(1)
        }
        _ => DefWindowProcW(h, m, wp, lp),
    }
}

fn create_window(r: RECT) -> R<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).ctx("module")?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: WINDOW_CLASS,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            WINDOW_CLASS,
            w!("EdgeWarp"),
            WS_POPUP | WS_VISIBLE,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            hinst,
            None,
        )
        .ctx("CreateWindowEx")
    }
}

struct Housekeeping {
    hwnd: HWND,
    tv: RECT,
    virt: RECT,
    hidden: Vec<isize>,
    last: Instant,
}

fn class_of(h: HWND) -> String {
    let mut b = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

unsafe extern "system" fn enum_cb(h: HWND, lp: LPARAM) -> BOOL {
    let hk = &mut *(lp.0 as *mut Housekeeping);
    if h == hk.hwnd || !IsWindowVisible(h).as_bool() {
        return TRUE;
    }
    let mut r = RECT::default();
    if GetWindowRect(h, &mut r).is_err() {
        return TRUE;
    }
    let cls = class_of(h);
    if cls == "Shell_SecondaryTrayWnd" {
        if inside(&hk.tv, (r.left + r.right) / 2, (r.top + r.bottom) / 2) {
            let _ = ShowWindow(h, SW_HIDE);
            if !hk.hidden.contains(&(h.0 as isize)) {
                hk.hidden.push(h.0 as isize);
            }
        }
        return TRUE;
    }
    if !inside(&hk.tv, (r.left + r.right) / 2, (r.top + r.bottom) / 2) {
        return TRUE;
    }
    let style = GetWindowLongW(h, GWL_STYLE) as u32;
    if style & WS_CHILD.0 != 0 {
        return TRUE;
    }
    let normal = (style & WS_CAPTION.0) == WS_CAPTION.0 || (style & WS_THICKFRAME.0) != 0;
    if !normal || IsIconic(h).as_bool() {
        return TRUE;
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4).is_ok() && cloaked != 0 {
        return TRUE;
    }
    // A real window ended up on the (hidden) TV part of the desktop: bring it back to the visible desktop.
    let zoomed = IsZoomed(h).as_bool();
    if zoomed {
        let _ = ShowWindow(h, SW_RESTORE);
        let _ = GetWindowRect(h, &mut r);
    }
    let (w, ht) = (r.right - r.left, r.bottom - r.top);
    let vw = hk.virt.right - hk.virt.left;
    let vh = hk.virt.bottom - hk.virt.top;
    let x = hk.virt.left + ((vw - w) / 2).max(0);
    let y = hk.virt.top + ((vh - ht) / 2).max(0);
    let _ = SetWindowPos(h, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    if zoomed {
        let _ = ShowWindow(h, SW_SHOWMAXIMIZED);
    }
    log(&format!("moved window '{cls}' from the TV area back onto the desktop"));
    TRUE
}

impl Housekeeping {
    fn tick(&mut self) {
        if self.last.elapsed() < Duration::from_millis(250) {
            return;
        }
        self.last = Instant::now();
        unsafe {
            // Keep the mouse on the virtual desktop unless some app (a game) set its own clip.
            let mut cur = RECT::default();
            let _ = GetClipCursor(&mut cur);
            let vs = RECT {
                left: GetSystemMetrics(SM_XVIRTUALSCREEN),
                top: GetSystemMetrics(SM_YVIRTUALSCREEN),
                right: GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN),
                bottom: GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN),
            };
            if cur == vs {
                let _ = ClipCursor(Some(&self.virt));
            }
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            let _ = EnumWindows(Some(enum_cb), LPARAM(self as *mut Housekeeping as isize));
        }
    }

    fn restore(&mut self) {
        unsafe {
            let _ = ClipCursor(None);
            for h in self.hidden.drain(..) {
                let _ = ShowWindow(HWND(h as *mut c_void), SW_SHOWNA);
            }
        }
    }
}

// ---------------------------------------------------------------- entry points

fn build_axes(cfg: &Config, tv_w: u32, tv_h: u32, virt: Option<(u32, u32)>) -> (lut::Axis, lut::Axis) {
    let ax = lut::axis(tv_w, cfg.center_x, cfg.mag_h, cfg.curve, virt.map(|v| v.0));
    let ay = lut::axis(tv_h, cfg.center_y, cfg.mag_v, cfg.curve, virt.map(|v| v.1));
    (ax, ay)
}

fn log_axes(ax: &lut::Axis, ay: &lut::Axis, tv: &display::Dev, cfg: &Config) {
    log(&format!(
        "warp: {}x{} panel <- {}x{} desktop, edge magnification {:.2}x wide / {:.2}x tall, curve {}",
        tv.w, tv.h, ax.virt_len, ay.virt_len, ax.mag, ay.mag, cfg.curve
    ));
}

fn publish(shared: &Arc<Mutex<Shared>>, cfg: &Config, tv: &display::Dev, vd: &display::Dev, ax: &lut::Axis, ay: &lut::Axis, msg: String) {
    let mut g = shared.lock().unwrap();
    g.cfg = cfg.clone();
    g.status = Status {
        virt_w: vd.w,
        virt_h: vd.h,
        tv_w: tv.w,
        tv_h: tv.h,
        actual_mag_h: ax.mag,
        actual_mag_v: ay.mag,
        profile_h: ax.profile(64),
        profile_v: ay.profile(40),
        ladder_mag_h: lut::LADDER_H.to_vec(),
        ladder_mag_v: lut::LADDER_V.to_vec(),
        busy: false,
        message: msg,
    };
}

/// Switch the virtual desktop to a new resolution while running. Returns the refreshed virtual display,
/// the TV's new rectangle, and the virtual monitor + its rectangle.
fn change_size(tv: &display::Dev, vd: &display::Dev, w: u32, h: u32, cfg: &Config) -> R<(display::Dev, RECT, HMONITOR, RECT)> {
    if !display::has_mode(&vd.name, w, h) {
        return Err(format!("{w} x {h} isn't offered by the virtual display yet. Turn EdgeWarp off and on once to refresh its list."));
    }
    log(&format!("changing desktop to {w}x{h}"));
    display::apply_on(tv, vd, w, h, cfg.refresh)?;
    std::thread::sleep(Duration::from_millis(300));
    if let Err(e) = display::set_scale(&vd.name, cfg.scale_percent) {
        log(&format!("could not re-apply scaling: {e}"));
    }
    let devs = display::list();
    let nvd = display::find_virtual(&devs, cfg).filter(|d| d.attached).ctx("the virtual display disappeared")?;
    let (_, tvr) = monitor_by_name(&tv.name)?;
    let (vm, vr) = monitor_by_name(&nvd.name)?;
    Ok((nvd, tvr, vm, vr))
}

/// Virtual desktop size for the current settings and TV: the natural size, snapped to the offered ladder.
pub fn virtual_size(cfg: &Config, tv_w: u32, tv_h: u32) -> (u32, u32) {
    lut::ladder_size(tv_w, tv_h, cfg.mag_h, cfg.mag_v)
}

/// Fullscreen compositor. Expects the virtual display to already be the main desktop.
pub fn run() -> R<()> {
    let mut cfg = Config::load();
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.ctx("RoInitialize")?;
    let devs = display::list();
    let mut vd = display::find_virtual(&devs, &cfg).filter(|d| d.attached).ctx("the virtual display is not active")?;
    let tv = display::find_tv(&devs, &cfg).ctx("TV not found")?;
    let (mut ax, mut ay) = build_axes(&cfg, tv.w, tv.h, Some((vd.w, vd.h)));
    log_axes(&ax, &ay, &tv, &cfg);
    let (_, tv_rect) = monitor_by_name(&tv.name)?;
    let (v_mon, v_rect) = monitor_by_name(&vd.name)?;

    let factory: IDXGIFactory2 = unsafe { CreateDXGIFactory1() }.ctx("DXGI factory")?;
    let adapter = adapter_for(&factory, &tv.name)?;
    let gpu = create_device(&adapter)?;
    let hwnd = create_window(tv_rect)?;
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: tv.w,
        Height: tv.h,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_NONE,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        ..Default::default()
    };
    let swap = unsafe { factory.CreateSwapChainForHwnd(&gpu.device, hwnd, &desc, None, None) }.ctx("swap chain")?;
    unsafe {
        let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
    }
    let back: ID3D11Texture2D = unsafe { swap.GetBuffer(0) }.ctx("back buffer")?;
    let mut rtv = None;
    unsafe { gpu.device.CreateRenderTargetView(&back, None, Some(&mut rtv)) }.ctx("render target")?;
    let rtv = rtv.ctx("render target")?;

    let mut warp = Warp::new(&gpu, &ax.lut, &ay.lut, cfg.filter)?;
    warp.overlay = cfg.overlay;
    let mut cap = Capture::new(&gpu, v_mon)?;
    unsafe {
        if RegisterHotKey(hwnd, HOTKEY_EXIT, MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, 'E' as u32).is_err() {
            log("warning: Ctrl+Alt+Shift+E is taken by another program");
        }
        if RegisterHotKey(hwnd, HOTKEY_SHOT, MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, 'S' as u32).is_err() {
            log("warning: Ctrl+Alt+Shift+S is taken by another program");
        }
    }
    let mut hk = Housekeeping { hwnd, tv: tv_rect, virt: v_rect, hidden: Vec::new(), last: Instant::now() - Duration::from_secs(1) };
    log(&format!("running: desktop {} {}x{} -> TV {} {}x{}", vd.name, vd.w, vd.h, tv.name, tv.w, tv.h));

    let shots = shots_dir();
    let shared = Arc::new(Mutex::new(Shared {
        cfg: cfg.clone(),
        status: Status::default(),
        pending: None,
        quit: false,
        shot: false,
        open_folder: false,
        shots_dir: shots.to_string_lossy().to_string(),
    }));
    publish(&shared, &cfg, &tv, &vd, &ax, &ay, String::new());
    server::start(shared.clone());
    let mut redraw = false;
    let mut frames: u64 = 0;
    let mut stat = Instant::now();
    let result = loop {
        unsafe {
            MsgWaitForMultipleObjects(Some(&[cap.event]), false, 50, QS_ALLINPUT);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if QUIT.load(Ordering::SeqCst) || shared.lock().unwrap().quit {
            log("exit requested");
            break Ok(());
        }

        // Settings changed from the control page.
        let pending = shared.lock().unwrap().pending.take();
        if let Some(mut next) = pending {
            shared.lock().unwrap().status.busy = true;
            let mut msg = String::new();
            let size_change = next.mag_h != cfg.mag_h || next.mag_v != cfg.mag_v;
            let shape_change = size_change || next.curve != cfg.curve || next.center_x != cfg.center_x || next.center_y != cfg.center_y;
            if size_change {
                let (w, h) = lut::ladder_size(tv.w, tv.h, next.mag_h, next.mag_v);
                if (w, h) != (vd.w, vd.h) {
                    match change_size(&tv, &vd, w, h, &next) {
                        Ok((nvd, tvr, vm, vr)) => {
                            vd = nvd;
                            unsafe {
                                let _ = SetWindowPos(hwnd, HWND_TOPMOST, tvr.left, tvr.top, tvr.right - tvr.left, tvr.bottom - tvr.top, SWP_NOACTIVATE);
                                let _ = ClipCursor(Some(&vr));
                            }
                            hk.tv = tvr;
                            hk.virt = vr;
                            cap = match Capture::new(&gpu, vm) {
                                Ok(c) => c,
                                Err(e) => break Err(e),
                            };
                            warp.drop_source();
                            msg = format!("Desktop is now {w} x {h}.");
                        }
                        Err(e) => {
                            log(&e);
                            msg = e;
                            next.mag_h = cfg.mag_h;
                            next.mag_v = cfg.mag_v;
                        }
                    }
                }
            }
            if shape_change {
                let (nax, nay) = build_axes(&next, tv.w, tv.h, Some((vd.w, vd.h)));
                ax = nax;
                ay = nay;
                if let Err(e) = warp.set_luts(&gpu, &ax.lut, &ay.lut) {
                    break Err(e);
                }
            }
            warp.filter = next.filter;
            warp.overlay = next.overlay;
            if next.scale_percent != cfg.scale_percent {
                match display::set_scale(&vd.name, next.scale_percent) {
                    Ok(()) => log(&format!("scaling set to {}%", next.scale_percent)),
                    Err(e) => {
                        msg = e;
                        next.scale_percent = cfg.scale_percent;
                    }
                }
            }
            cfg = next;
            cfg.save();
            publish(&shared, &cfg, &tv, &vd, &ax, &ay, msg);
            redraw = true;
        }

        if let Some(f) = cap.latest() {
            let (tex, w, h) = match frame_texture(&f) {
                Ok(t) => t,
                Err(e) => break Err(e),
            };
            if let Err(e) = warp.take(&gpu, &tex, w, h) {
                break Err(e);
            }
            drop(f);
            redraw = true;
        }
        // Screenshots (control page button or Ctrl+Alt+Shift+S).
        let (want_shot, want_open) = {
            let mut g = shared.lock().unwrap();
            let r = (std::mem::take(&mut g.shot) | SHOT.swap(false, Ordering::SeqCst), std::mem::take(&mut g.open_folder));
            r
        };
        if want_shot {
            if let Err(e) = take_screenshots(&gpu, &warp, &tv, &shots, &shared) {
                log(&format!("screenshot failed: {e}"));
                shared.lock().unwrap().status.message = format!("Screenshot failed: {e}");
            }
        }
        if want_open {
            let _ = std::fs::create_dir_all(&shots);
            let _ = std::process::Command::new("explorer.exe").arg(&shots).spawn();
        }

        if redraw && warp.has_source() {
            redraw = false;
            warp.draw(&gpu, &rtv);
            let hr = unsafe { swap.Present(1, DXGI_PRESENT(0)) };
            if hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET {
                break Err(format!("GPU was reset ({hr:?})"));
            } else if hr.is_err() {
                log(&format!("Present returned {hr:?}"));
            }
            frames += 1;
        }
        hk.tick();
        if stat.elapsed() > Duration::from_secs(60) {
            log(&format!("{frames} frames in the last minute"));
            frames = 0;
            stat = Instant::now();
        }
    };
    hk.restore();
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    result
}

/// Development check, changes nothing: capture the TV as it is now, warp it offscreen and write PNGs.
pub fn test(out_dir: &str) -> R<()> {
    let cfg = Config::load();
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.ctx("RoInitialize")?;
    let devs = display::list();
    let tv = display::find_tv(&devs, &cfg).ctx("TV not found")?;
    let (ax, ay) = build_axes(&cfg, tv.w, tv.h, None);
    log_axes(&ax, &ay, &tv, &cfg);
    let (tv_mon, _) = monitor_by_name(&tv.name)?;
    let factory: IDXGIFactory2 = unsafe { CreateDXGIFactory1() }.ctx("DXGI factory")?;
    let gpu = create_device(&adapter_for(&factory, &tv.name)?)?;
    let mut warp = Warp::new(&gpu, &ax.lut, &ay.lut, cfg.filter)?;
    let mut cap = Capture::new(&gpu, tv_mon)?;
    unsafe { WaitForSingleObject(cap.event, 3000) };
    let f = cap.latest().ctx("no frame captured within 3 s")?;
    let (tex, sw, sh) = frame_texture(&f)?;
    warp.take(&gpu, &tex, sw, sh)?;
    drop(f);
    // The TV capture is bigger than the virtual desktop: use its middle part at 1:1.
    warp.offs = [((sw as f32 - ax.virt_len as f32) * 0.5).round(), ((sh as f32 - ay.virt_len as f32) * 0.5).round()];

    let rt_desc = D3D11_TEXTURE2D_DESC {
        Width: tv.w,
        Height: tv.h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let mut rt = None;
    unsafe { gpu.device.CreateTexture2D(&rt_desc, None, Some(&mut rt)) }.ctx("render texture")?;
    let rt = rt.ctx("render texture")?;
    let mut rtv = None;
    unsafe { gpu.device.CreateRenderTargetView(&rt, None, Some(&mut rtv)) }.ctx("rtv")?;
    let rtv = rtv.ctx("rtv")?;

    let t0 = Instant::now();
    for _ in 0..30 {
        warp.draw(&gpu, &rtv);
    }
    let out = readback(&gpu, &rt, tv.w, tv.h)?;
    log(&format!("test: 30 warps of {}x{} incl. readback took {:?}", tv.w, tv.h, t0.elapsed()));
    let src = readback(&gpu, &warp.src.as_ref().unwrap().0, sw, sh)?;

    std::fs::create_dir_all(out_dir).ctx("output folder")?;
    let p = |n: &str| std::path::Path::new(out_dir).join(n);
    save_png(&p("warped_overview.png"), &downscale(&out, tv.w, tv.h, 4), tv.w / 4, tv.h / 4)?;
    save_png(&p("original_overview.png"), &downscale(&src, sw, sh, 4), sw / 4, sh / 4)?;
    let (cw, ch) = (1400u32, 800u32);
    for (name, x, y) in [
        ("center", tv.w / 2 - cw / 2, tv.h / 2 - ch / 2),
        ("right_edge", tv.w - cw, tv.h / 2 - ch / 2),
        ("top_right_corner", tv.w - cw, 0),
    ] {
        save_png(&p(&format!("warped_{name}.png")), &crop(&out, tv.w, x, y, cw, ch), cw, ch)?;
        save_png(&p(&format!("original_{name}.png")), &crop(&src, sw, x, y, cw, ch), cw, ch)?;
    }
    let report = format!(
        "panel {}x{}, virtual desktop {}x{}, magnification at edges {:.2}x wide / {:.2}x tall\nleft-edge pixel samples desktop x={:.1}, center pixel {}: x={:.2}, right-edge: x={:.1}\nlocal magnification: center {:.3}, right edge {:.3}\n",
        tv.w, tv.h, ax.virt_len, ay.virt_len, ax.mag, ay.mag,
        ax.lut[0], tv.w / 2, ax.lut[tv.w as usize / 2], ax.lut[tv.w as usize - 1],
        ax.mag_at(tv.w as usize / 2), ax.mag_at(tv.w as usize - 2)
    );
    std::fs::write(p("report.txt"), &report).ctx("report")?;
    log(&format!("test written to {out_dir}"));
    Ok(())
}

/// Pictures\EdgeWarp Screenshots
fn shots_dir() -> std::path::PathBuf {
    let pics = std::env::var("USERPROFILE").map(|p| std::path::PathBuf::from(p).join("Pictures")).unwrap_or_else(|_| exe_dir());
    let pics = unsafe {
        windows::Win32::UI::Shell::SHGetKnownFolderPath(&windows::Win32::UI::Shell::FOLDERID_Pictures, windows::Win32::UI::Shell::KF_FLAG_DEFAULT, None)
    }
    .ok()
    .and_then(|p| {
        let s = unsafe { p.to_string() }.ok();
        unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const c_void)) };
        s.map(std::path::PathBuf::from)
    })
    .unwrap_or(pics);
    pics.join("EdgeWarp Screenshots")
}

/// Grab the desktop (as Windows draws it) and the warped TV image right now; encode and save them on a thread.
fn take_screenshots(gpu: &Gpu, warp: &Warp, tv: &display::Dev, dir: &std::path::Path, shared: &Arc<Mutex<Shared>>) -> R<()> {
    let (src, _, sw, sh) = warp.src.as_ref().ctx("no desktop frame yet")?;
    let (sw, sh) = (*sw, *sh);
    let desc = D3D11_TEXTURE2D_DESC {
        Width: tv.w,
        Height: tv.h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let mut rt = None;
    unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut rt)) }.ctx("screenshot texture")?;
    let rt = rt.ctx("screenshot texture")?;
    let mut rtv = None;
    unsafe { gpu.device.CreateRenderTargetView(&rt, None, Some(&mut rtv)) }.ctx("screenshot target")?;
    warp.draw(gpu, &rtv.ctx("screenshot target")?);
    let tv_rgb = readback(gpu, &rt, tv.w, tv.h)?;
    let desk_rgb = readback(gpu, src, sw, sh)?;

    std::fs::create_dir_all(dir).ctx("screenshot folder")?;
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let stamp = format!("{:04}-{:02}-{:02} {:02}.{:02}.{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let (dir, tw, th, shared) = (dir.to_path_buf(), tv.w, tv.h, shared.clone());
    shared.lock().unwrap().status.message = "Saving screenshots…".into();
    std::thread::spawn(move || {
        let p = |n: &str| dir.join(format!("EdgeWarp {stamp} - {n}.png"));
        // Side by side at the same height: what Windows draws (left) and what the TV shows (right).
        let hh = 2160u32;
        let dw = (sw as f64 * hh as f64 / sh as f64).round() as u32;
        let tw2 = (tw as f64 * hh as f64 / th as f64).round() as u32;
        let gap = 48u32;
        let cw = dw + gap + tw2;
        let mut side = vec![28u8; (cw * hh * 3) as usize];
        blit(&mut side, cw, &resize(&desk_rgb, sw, sh, dw, hh), dw, hh, 0);
        blit(&mut side, cw, &resize(&tv_rgb, tw, th, tw2, hh), tw2, hh, dw + gap);
        let r = save_png(&p("1 desktop (what Windows draws)"), &desk_rgb, sw, sh)
            .and_then(|_| save_png(&p("2 TV (what you see)"), &tv_rgb, tw, th))
            .and_then(|_| save_png(&p("3 side by side"), &side, cw, hh));
        let msg = match r {
            Ok(()) => format!("Saved 3 screenshots ({stamp})."),
            Err(e) => format!("Screenshot failed: {e}"),
        };
        log(&msg);
        shared.lock().unwrap().status.message = msg;
    });
    Ok(())
}

/// Area-average resize (used for downscaling).
fn resize(rgb: &[u8], w: u32, h: u32, ow: u32, oh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (ow * oh * 3) as usize];
    let (sx, sy) = (w as f64 / ow as f64, h as f64 / oh as f64);
    for y in 0..oh {
        let y0 = (y as f64 * sy) as u32;
        let y1 = (((y + 1) as f64 * sy).ceil() as u32).clamp(y0 + 1, h);
        for x in 0..ow {
            let x0 = (x as f64 * sx) as u32;
            let x1 = (((x + 1) as f64 * sx).ceil() as u32).clamp(x0 + 1, w);
            let mut s = [0u32; 3];
            for yy in y0..y1 {
                let row = (yy * w) as usize;
                for xx in x0..x1 {
                    let o = (row + xx as usize) * 3;
                    s[0] += rgb[o] as u32;
                    s[1] += rgb[o + 1] as u32;
                    s[2] += rgb[o + 2] as u32;
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            let o = ((y * ow + x) * 3) as usize;
            out[o] = (s[0] / n) as u8;
            out[o + 1] = (s[1] / n) as u8;
            out[o + 2] = (s[2] / n) as u8;
        }
    }
    out
}

fn blit(dst: &mut [u8], dw: u32, src: &[u8], sw: u32, sh: u32, x: u32) {
    for y in 0..sh {
        let d = ((y * dw + x) * 3) as usize;
        let s = (y * sw * 3) as usize;
        dst[d..d + (sw * 3) as usize].copy_from_slice(&src[s..s + (sw * 3) as usize]);
    }
}

fn readback(gpu: &Gpu, tex: &ID3D11Texture2D, w: u32, h: u32) -> R<Vec<u8>> {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    unsafe { tex.GetDesc(&mut d) };
    let sd = D3D11_TEXTURE2D_DESC {
        Width: d.Width,
        Height: d.Height,
        MipLevels: 1,
        ArraySize: 1,
        Format: d.Format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..Default::default()
    };
    let mut st = None;
    unsafe { gpu.device.CreateTexture2D(&sd, None, Some(&mut st)) }.ctx("staging")?;
    let st = st.ctx("staging")?;
    unsafe { gpu.ctx.CopyResource(&st, tex) };
    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { gpu.ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)) }.ctx("map")?;
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        let row = unsafe { std::slice::from_raw_parts((m.pData as *const u8).add((y * m.RowPitch) as usize), (w * 4) as usize) };
        for px in row.chunks_exact(4) {
            rgb.extend_from_slice(&[px[2], px[1], px[0]]); // BGRA -> RGB
        }
    }
    unsafe { gpu.ctx.Unmap(&st, 0) };
    Ok(rgb)
}

fn downscale(rgb: &[u8], w: u32, h: u32, k: u32) -> Vec<u8> {
    let (ow, oh) = (w / k, h / k);
    let mut out = vec![0u8; (ow * oh * 3) as usize];
    for y in 0..oh {
        for x in 0..ow {
            for c in 0..3 {
                let mut s = 0u32;
                for dy in 0..k {
                    for dx in 0..k {
                        s += rgb[(((y * k + dy) * w + x * k + dx) * 3 + c) as usize] as u32;
                    }
                }
                out[((y * ow + x) * 3 + c) as usize] = (s / (k * k)) as u8;
            }
        }
    }
    out
}

fn crop(rgb: &[u8], w: u32, x: u32, y: u32, cw: u32, ch: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((cw * ch * 3) as usize);
    for r in y..y + ch {
        let s = ((r * w + x) * 3) as usize;
        out.extend_from_slice(&rgb[s..s + (cw * 3) as usize]);
    }
    out
}

fn save_png(path: &std::path::Path, rgb: &[u8], w: u32, h: u32) -> R<()> {
    let f = std::fs::File::create(path).ctx("png file")?;
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::Fast);
    let mut wr = e.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(rgb).map_err(|e| e.to_string())?;
    Ok(())
}
