//! The draw thread: a flip-model swap chain on the window, and on it, at each refresh of the
//! display, the newest decoded picture with the interface over it.
//!
//! The window has no surface of Windows' own. What is on it is two layers put together by the
//! desktop's compositor (DirectComposition): below, the picture, in a swap chain of 10 bits a
//! channel that is only there while a session is, and only where the picture goes; above it,
//! the interface, which Direct2D draws straight into a second swap chain of 8 bits a channel
//! with transparency (Direct2D doesn't draw into a 10-bit buffer). Where neither has anything,
//! the window's backdrop shows: Mica. The picture's own way to the screen is as it was: the
//! decoder's texture sampled straight into the 10-bit buffer. All of this, Direct2D included,
//! happens on this thread, so the interface never holds the device's lock from another.
//!
//! The swap chain holds one picture in waiting at most and says, through a handle to wait on,
//! when it has room for the next: about once a refresh of the display. This thread waits for
//! that and then draws whatever is newest; what the decoder finished meanwhile and was replaced
//! is never seen. The waiting is done on the handle and not inside `Present`, which would hold
//! the device's lock all the while and keep the decoder out: decoding would then go at the
//! display's rate instead of the stream's (seen: 60 a second decoded of a 120 Hz stream).
//! The picture is two planes (Y, and CbCr interleaved) of one slice of the decoder's texture,
//! or, for a picture decoded on the CPU, three textures of its own (Y, Cb, Cr); a pixel shader
//! turns limited-range BT.709 into RGB, or BT.2020 PQ into PQ (an HDR screen) or into SDR.
//! Presenting is always at the display's refresh: variable refresh was measured not to work
//! for the swap chains made here (see `chain_flags`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, DXGI_STATUS_OCCLUDED, HANDLE, HWND, S_OK, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE2DARRAY, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::core::{Interface, PCSTR};

use crate::decode::Picture;
use crate::gpu::Gpu;
use crate::stream::{Scene, unpack};
use crate::ui::paint::Painter;

/// A triangle that covers the viewport, made from the vertex number alone, and the conversion.
/// The planes are sampled as array textures because that is what the decoder's texture is.
const SHADER: &str = r"
struct Corner { float4 pos : SV_Position; float2 uv : TEXCOORD0; };

Corner vs(uint n : SV_VertexID) {
    Corner c;
    c.uv = float2((n << 1) & 2, n & 2);
    c.pos = float4(c.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return c;
}

Texture2DArray<float4> luma : register(t0);
Texture2DArray<float2> chroma : register(t1);
// A picture decoded on the CPU has Cb and Cr apart: Cb in `chroma`'s first channel, Cr here.
Texture2DArray<float> cr : register(t2);
SamplerState smooth : register(s0);

// `visible`: the part of the texture that is picture (it is the coded size, a little larger),
// and `last`, the last place to sample so that nothing beyond the edge is blended in.
// `chroma_last`: the same for the chroma planes, which in 4:2:0 are half the size, so their
// last texel's centre is further in (`sample_limits`).
// `scale` turns a normalised sample into a code value at the picture's bit depth; `black`,
// `yrange`, `mid` and `crange` are the code values of the range's ends.
// `mode`: 0 BT.709 (SDR, as before); 1 BT.2020 with PQ, to a swap chain that is itself PQ
// BT.2020 (an HDR screen); 2 the same tone-mapped to SDR (a screen that isn't HDR).
// `white` and `peak`: where the stream's SDR white and brightest sit, in nits. `planar`: Cr
// is in a texture of its own. `here_white` and `here_peak`: this screen's SDR white (Windows'
// SDR content brightness) and brightest, in nits, for mode 1.
cbuffer Picture : register(b0) {
    float2 visible;
    float2 last;
    float scale, black, yrange, mid;
    float crange;
    float mode, white, peak;
    float planar, here_white, here_peak, layout;
    float2 chroma_last;
};

float3 pq_nits(float3 e) {
    float3 p = pow(saturate(e), 1.0 / 78.84375);
    return 10000.0 * pow(max(p - 0.8359375, 0) / (18.8515625 - 18.6875 * p), 1.0 / 0.1593017578125);
}

float3 nits_pq(float3 n) {
    float3 y = pow(saturate(n / 10000.0), 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * y) / (1.0 + 18.6875 * y), 78.84375);
}

// Light with SDR white at 1, whose brightest is `top`, fitted under `room`: unchanged up to
// `knee`, and above it brought down along a curve that leaves the knee smoothly and puts `top`
// on `room` (extended Reinhard, on the largest channel, which keeps hues).
float3 fit(float3 lin, float top, float room, float knee) {
    float m = max(max(lin.r, lin.g), lin.b);
    if (top <= room || m <= knee) return min(lin, room);
    if (room - knee < 1e-3) return lin * (room / m);
    float x = (m - knee) / (room - knee);
    float xmax = (top - knee) / (room - knee);
    float y = x * (1.0 + x / (xmax * xmax)) / (1.0 + x);
    return lin * ((knee + (room - knee) * min(y, 1.0)) / m);
}

float4 ps(Corner c) : SV_Target {
    float2 place = c.uv * visible;
    float3 at = float3(min(place, last), 0);
    float3 cat = float3(min(place, chroma_last), 0);
    float4 l = luma.Sample(smooth, at);
    float3 s = float3(l.x, 0, 0);
    if (layout > 0.5) {
        // 4:4:4 as the card decodes it, all in `luma`. Y410 (viewed as R10G10B10A2): U in red,
        // Y in green, V in blue. AYUV (R8G8B8A8): V in red, U in green, Y in blue. s is Y, U, V.
        s = layout < 1.5 ? l.grb : l.bgr;
    } else {
        s.yz = planar > 0.5 ? float2(chroma.Sample(smooth, cat).x, cr.Sample(smooth, cat)) : chroma.Sample(smooth, cat);
    }
    float y = (s.x * scale - black) / yrange;
    float2 cc = (s.yz * scale - mid) / crange;
    if (mode < 0.5) {
        // Limited-range BT.709, the same numbers as the Linux viewer.
        return float4(y + 1.5748 * cc.y, y - 0.1873 * cc.x - 0.4681 * cc.y, y + 1.8556 * cc.x, 1);
    }
    // The BT.2020 (non-constant luminance) matrix: R'G'B' in PQ.
    float3 e = saturate(float3(y + 1.4746 * cc.y, y - 0.16455 * cc.x - 0.57135 * cc.y, y + 1.8814 * cc.x));
    if (mode < 1.5) {
        // To this HDR screen: the stream's SDR white onto this screen's (a Mac puts its desktop
        // at 100 nits; Windows' white here may be 240), its highlights fitted under this
        // screen's brightest. Primaries stay BT.2020, as the swap chain is. Everything up to
        // white is kept exactly (the knee is never below it).
        float room = max(here_peak / here_white, 1.0);
        float3 rel = fit(pq_nits(e) / white, peak / white, room, max(1.0, 0.75 * room));
        return float4(nits_pq(rel * here_white), 1);
    }
    // To SDR: linear light with SDR white at 1, BT.2020 to BT.709 primaries, the highlights
    // fitted under the screen's white with the knee at 90 % of it, then the screen's gamma.
    // So the stream's white comes out at 95 % (it was brought down to about half when the
    // stream's peak was put on white: a desktop's white text showed as grey 189 of 255).
    float3 lin = pq_nits(e) / white;
    lin = max(mul(float3x3(1.6605, -0.5876, -0.0728, -0.1246, 1.1329, -0.0083, -0.0182, -0.1006, 1.1187), lin), 0);
    return float4(pow(saturate(fit(lin, max(peak / white, 1.0), 1.0, 0.9)), 1.0 / 2.2), 1);
}

// The computer's cursor over the picture (`Drawer::draw_pointer`): its shape, premultiplied
// sRGB as the computer sends it, drawn through a viewport that is the cursor's place and
// blended over the picture. `pointer_pq`: the swap chain is PQ BT.2020, so the shape's colours
// go there at this screen's SDR white (`pointer_white`, nits), as SDR content is shown.
Texture2D<float4> pointer : register(t3);
cbuffer Pointer : register(b1) {
    float pointer_pq, pointer_white, pointer_unused0, pointer_unused1;
};

float4 ps_pointer(Corner c) : SV_Target {
    float4 p = pointer.Sample(smooth, c.uv);
    if (pointer_pq < 0.5 || p.a <= 0.0) return p;
    float3 s = saturate(p.rgb / p.a);
    float3 lin = s <= 0.04045 ? s / 12.92 : pow((s + 0.055) / 1.055, 2.4);
    // BT.709 to BT.2020 primaries.
    lin = mul(float3x3(0.6274, 0.3293, 0.0433, 0.0691, 0.9195, 0.0114, 0.0164, 0.0880, 0.8956), lin);
    return float4(nits_pq(lin * pointer_white) * p.a, p.a);
}
";

/// The floats of the shader's `Picture` constants, padded to whole registers of four.
const PICTURE_CONSTANTS: usize = 20;

/// The last place the shader samples each plane, normalised as the sampler reads it: the
/// centre of the last texel that is picture, so that bilinear filtering takes nothing from
/// beyond the picture's edge. The decoder's texture is often larger than the picture (FFmpeg
/// aligns D3D11VA surfaces to 128 for HEVC and AV1), and what is there is not picture: it may
/// be zero (the Direct3D 12 encoder's padding was), which in the chroma is green.
///
/// `visible` is the picture's size and `texture` the luma texture's, in luma samples; `sub`
/// how many luma samples there are to a chroma sample across and down. A chroma plane is the
/// texture's size divided by `sub`, rounded up, and so is the picture's part of it; its last
/// texel's centre is then half a chroma texel in from that edge, which for 4:2:0 of even width
/// is `(vw - 1) / tw`, not the luma's `(vw - 0.5) / tw` (that would be a quarter of a chroma
/// texel beyond it, and blend a quarter of the texel past the picture into its last column).
///
/// Returns `[luma x, luma y, chroma x, chroma y]`.
fn sample_limits(visible: (u32, u32), texture: (u32, u32), sub: (u32, u32)) -> [f32; 4] {
    let last = |visible: u32, texture: u32, sub: u32| (visible.div_ceil(sub) as f32 - 0.5) / texture.div_ceil(sub) as f32;
    [last(visible.0, texture.0, 1), last(visible.1, texture.1, 1), last(visible.0, texture.0, sub.0), last(visible.1, texture.1, sub.1)]
}

fn compile(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    let (mut code, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    // SAFETY: the source and names live through the call; blobs are read within their size.
    unsafe {
        let done = D3DCompile(SHADER.as_ptr() as *const _, SHADER.len(), None, None, None, entry, target, 0, 0, &mut code, Some(&mut errors));
        if let Err(e) = done {
            let said = errors.map(|b| String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())).into_owned()).unwrap_or_default();
            bail!("compile the shader: {e}: {said}");
        }
        let code = code.context("no shader code")?;
        Ok(std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize()).to_vec())
    }
}

/// The two planes of one slice, as the shader reads them; or three, for a picture decoded on
/// the CPU (Cb in `chroma`, Cr in `cr`).
#[derive(Clone)]
struct Planes {
    luma: ID3D11ShaderResourceView,
    chroma: ID3D11ShaderResourceView,
    cr: Option<ID3D11ShaderResourceView>,
    /// Luma samples to a chroma sample, across and down: (2, 2) for 4:2:0, (1, 1) for 4:4:4.
    sub: (u32, u32),
}

/// The computer's cursor as the draw thread draws it over the picture: its shape, and where its
/// hot spot is, as fractions of the picture (the session's `cursor_at`).
#[derive(Clone)]
struct PointerAt {
    shape: Arc<remoteman_core::CursorShape>,
    at: (f32, f32),
}

impl PartialEq for PointerAt {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shape, &other.shape) && self.at == other.at
    }
}

/// What the cursor's pass draws with: its shader, blending (premultiplied), a rasteriser that
/// cuts to the picture, its constants, and the shape in a texture (made again for a new shape).
struct PointerPass {
    ps: ID3D11PixelShader,
    blend: ID3D11BlendState,
    cut: ID3D11RasterizerState,
    constants: ID3D11Buffer,
    shape: Option<(usize, ID3D11ShaderResourceView)>,
}

impl PointerPass {
    fn new(device: &ID3D11Device) -> Result<Self> {
        let code = compile(windows::core::s!("ps_pointer"), windows::core::s!("ps_5_0"))?;
        // SAFETY: Direct3D calls with descriptions that live through each call.
        unsafe {
            let (mut ps, mut blend, mut cut, mut constants) = (None, None, None, None);
            device.CreatePixelShader(&code, None, Some(&mut ps))?;
            let mut b = D3D11_BLEND_DESC::default();
            b.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            device.CreateBlendState(&b, Some(&mut blend))?;
            let r = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ScissorEnable: true.into(), ..Default::default() };
            device.CreateRasterizerState(&r, Some(&mut cut))?;
            let c = D3D11_BUFFER_DESC { ByteWidth: 16, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            device.CreateBuffer(&c, None, Some(&mut constants))?;
            Ok(Self { ps: ps.context("no cursor shader")?, blend: blend.context("no blend state")?, cut: cut.context("no rasteriser state")?, constants: constants.context("no constant buffer")?, shape: None })
        }
    }

    /// The shape's texture, made if the shape is new; `None` for a shape with nothing to draw.
    fn shape(&mut self, device: &ID3D11Device, shape: &Arc<remoteman_core::CursorShape>) -> Option<ID3D11ShaderResourceView> {
        let key = Arc::as_ptr(shape) as usize;
        if let Some((of, view)) = &self.shape {
            if *of == key {
                return Some(view.clone());
            }
        }
        let (w, h) = (shape.width, shape.height);
        if w == 0 || h == 0 || shape.rgba.len() != (w * h * 4) as usize {
            return None;
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            // Premultiplied RGBA, as the computer sends it.
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let data = D3D11_SUBRESOURCE_DATA { pSysMem: shape.rgba.as_ptr() as *const _, SysMemPitch: w * 4, SysMemSlicePitch: 0 };
        let (mut texture, mut view) = (None, None);
        // SAFETY: the pixels are `w * h * 4` bytes (checked) and live through the call.
        unsafe {
            device.CreateTexture2D(&desc, Some(&data), Some(&mut texture)).ok()?;
            device.CreateShaderResourceView(texture.as_ref()?, None, Some(&mut view)).ok()?;
        }
        let view = view?;
        say!("drawing: the computer's cursor ({w}x{h}, hot spot {},{}) over the picture, in its own pass", shape.hot_x, shape.hot_y);
        self.shape = Some((key, view.clone()));
        Some(view)
    }
}

/// Where the picture goes: a window of our own, with the interface drawn in a layer over it,
/// or the WinUI 3 app's `SwapChainPanel`, which has been given the swap chain already and
/// draws everything else itself.
pub enum Surface {
    Window(HWND),
    /// A video-only DirectComposition window (the GPUI app draws all session chrome above it).
    #[allow(dead_code)]
    Video(HWND),
    #[allow(dead_code)]
    Panel(IDXGISwapChain1),
    /// The engine's full-screen window (`full.rs`): the picture in an HWND flip swap chain
    /// that may tear, so a monitor that varies its refresh can follow the frames. When `with_ui`
    /// is true, a Direct2D interface layer is hung over it; when false, the GPUI app draws the
    /// session overlay above it.
    #[allow(dead_code)]
    Full(HWND, bool),
}

/// Full screen's presenting: the window's swap chain is on a device of its own, which does
/// nothing but present (measured: on the device that decodes, or that also presents into the
/// panel's swap chain, the desktop shows it as an overlay at the monitor's fixed rate, and the
/// monitor doesn't vary its refresh). The picture is drawn on the engine's device into `stage`,
/// which both devices open; each holds its keyed mutex while it uses it (key 0: the engine
/// draws, key 1: it is copied into the window's back buffer).
struct Presenter {
    gpu: Gpu,
    stage: ID3D11Texture2D,
    stage_lock: IDXGIKeyedMutex,
    shared: ID3D11Texture2D,
    shared_lock: IDXGIKeyedMutex,
}

struct KeyedMutexGuard<'a> {
    lock: &'a IDXGIKeyedMutex,
    release_key: u64,
}

impl<'a> KeyedMutexGuard<'a> {
    unsafe fn acquire(lock: &'a IDXGIKeyedMutex, key: u64, timeout_ms: u32, label: &str) -> Result<Self> {
        let hr = unsafe { (lock.vtable().AcquireSync)(lock.as_raw(), key, timeout_ms) };
        anyhow::ensure!(hr == S_OK, "{label}: AcquireSync({key}) returned {hr:?}");
        Ok(Self { lock, release_key: key })
    }

    fn release_as(mut self, key: u64) -> Result<()> {
        self.release_key = key;
        let lock = self.lock;
        std::mem::forget(self);
        // SAFETY: we own the keyed mutex acquired above.
        unsafe { lock.ReleaseSync(key)? };
        Ok(())
    }
}

impl Drop for KeyedMutexGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: release back with the original key on early return/unwind.
        unsafe {
            let _ = self.lock.ReleaseSync(self.release_key);
        }
    }
}

impl Presenter {
    /// The stage, `width`×`height` in `format`, made on the engine's device and opened on the
    /// presenting one.
    fn stage(engine: &Gpu, presenter: Gpu, width: u32, height: u32, format: DXGI_FORMAT) -> Result<Self> {
        // SAFETY: Direct3D calls on interfaces held here, with a description that lives through
        // each call.
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 as u32,
            };
            let mut stage = None;
            engine.device.CreateTexture2D(&desc, None, Some(&mut stage)).context("the picture's stage")?;
            let stage: ID3D11Texture2D = stage.context("no stage")?;
            let handle = stage.cast::<IDXGIResource>()?.GetSharedHandle()?;
            let mut shared: Option<ID3D11Texture2D> = None;
            presenter.device.OpenSharedResource(handle, &mut shared).context("open the stage on the presenting device")?;
            let shared = shared.context("no stage on the presenting device")?;
            Ok(Self { stage_lock: stage.cast()?, shared_lock: shared.cast()?, stage, shared, gpu: presenter })
        }
    }

    /// Copy the stage into the swap chain's back buffer, on the presenting device.
    fn copy(&self, swap: &IDXGISwapChain1) -> Result<()> {
        // SAFETY: calls on interfaces held here; the keyed mutex is acquired strictly (S_OK) and
        // released even if `GetBuffer` fails.
        unsafe {
            let guard = KeyedMutexGuard::acquire(&self.shared_lock, 1, 1000, "the stage's turn")?;
            let back: ID3D11Texture2D = swap.GetBuffer(0)?;
            self.gpu.context.CopyResource(&back, &self.shared);
            guard.release_as(0)?;
        }
        Ok(())
    }
}
/// The window's layers above the picture, and the compositor's side (none for a panel).
struct Layers {
    painter: Painter,
    /// The interface's layer, and what Direct2D draws into it through (made anew when the
    /// window changes size).
    ui_swap: IDXGISwapChain1,
    ui_target: Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1>,
    /// The device, the window's target (kept alive), and the picture's layer (none in full
    /// screen, where the picture is the window's own swap chain).
    dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    video_visual: Option<IDCompositionVisual>,
    /// The interface's layer and what it hangs from; in full screen it hangs there only while
    /// it shows something (`ui_on`).
    root: IDCompositionVisual,
    ui_visual: IDCompositionVisual,
    ui_on: bool,
}

/// DirectComposition host for a video-only underlay window (`Surface::Video`).
struct VideoComp {
    dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _root: IDCompositionVisual,
    video_visual: IDCompositionVisual,
}

struct Drawer {
    gpu: Gpu,
    swap: IDXGISwapChain1,
    /// Signalled when the swap chain has room for another picture.
    room: HANDLE,
    target: Option<ID3D11RenderTargetView>,
    /// The size the swap chain's buffers are now.
    size: (u32, u32),
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    constants: ID3D11Buffer,
    /// Views on the decoder's slices, made once each: the decoder goes round a small pool.
    views: HashMap<(usize, u32), Planes>,
    /// Set once the driver has refused a view on a decoder texture: from then on each picture
    /// is copied (on the GPU) into `own`, a texture made for sampling.
    copying: bool,
    own: Option<(ID3D11Texture2D, Planes, (u32, u32, DXGI_FORMAT))>,
    /// The picture on screen, kept for drawing again when the window or the interface changes.
    shown: Option<Picture>,
    layers: Option<Layers>,
    video_comp: Option<VideoComp>,
    /// The part of the window the picture's layer is cut to (`None`: not shown at all).
    clip: Option<Option<(i32, i32, i32, i32)>>,
    /// A panel's scale (pixels to one of the app's units) the swap chain is set to undo.
    scale: (f32, f32),
    /// The swap chain is in PQ BT.2020 now (else sRGB).
    pq: bool,
    /// What the picture's swap chain was made with, and so is resized with; whether that
    /// lets it tear.
    flags: DXGI_SWAP_CHAIN_FLAG,
    tears: bool,
    /// Wait for room before anything else and present every picture as it comes
    /// (`REMOTEMAN_PRESENT=fifo`: as before 2026-11-29, for measuring), not hold one back.
    fifo: bool,
    cadence: Cadence,
    /// Full screen's own presenting device and the stage the picture is drawn into.
    presenter: Option<Presenter>,
    /// The computer's cursor's pass over the picture.
    pointer: PointerPass,
}

impl Drop for Drawer {
    fn drop(&mut self) {
        if !self.room.is_invalid() && !self.room.0.is_null() {
            // SAFETY: owned waitable handle returned by GetFrameLatencyWaitableObject.
            unsafe {
                let _ = CloseHandle(self.room);
            }
        }
    }
}

/// Whether DXGI lets this device's swap chains present with tearing allowed, which variable
/// refresh needs: a monitor that varies its refresh can then show a picture the moment it is
/// presented instead of at its next refresh.
pub fn tearing_supported(gpu: &Gpu) -> bool {
    // SAFETY: a DXGI query into a value that lives through the call.
    unsafe {
        let Ok(factory) = gpu.device.cast::<IDXGIDevice>().and_then(|d| d.GetAdapter()).and_then(|a| a.GetParent::<IDXGIFactory5>()) else { return false };
        let mut allowed = windows::core::BOOL(0);
        factory.CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, &mut allowed as *mut _ as *mut _, 4).is_ok() && allowed.as_bool()
    }
}

/// The flags the picture's swap chain is made with, and resized with (they must stay the same).
/// Not allowed to tear: a swap chain for composition (the panel's, the old window's layer) was
/// measured not to make a monitor vary its refresh even in full screen with tearing allowed
/// (an RTX 5090 and an ASUS XG32UCWMG at 240 Hz: its vertical blanks stayed 4.17 ms apart for
/// pictures presented 100 a second, where an HWND swap chain's followed them, 10 ms apart).
/// Full screen's HWND swap chain (`Surface::Full`) is made on its own, and may tear.
fn chain_flags(_gpu: &Gpu) -> DXGI_SWAP_CHAIN_FLAG {
    WAITABLE
}

/// The picture's swap chain as it is made for a window's layer or for a panel.
fn picture_chain(gpu: &Gpu, width: u32, height: u32) -> Result<IDXGISwapChain1> {
    // SAFETY: DXGI calls on interfaces held here, with a description that lives through each.
    unsafe {
        let factory: IDXGIFactory2 = gpu.device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
        let mut desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width.max(8),
            Height: height.max(8),
            Format: DXGI_FORMAT_R10G10B10A2_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: chain_flags(gpu).0 as u32,
            ..Default::default()
        };
        // The stream is 10-bit, so the picture's buffers are too where that is allowed.
        Ok(match factory.CreateSwapChainForComposition(&gpu.device, &desc, None) {
            Ok(swap) => swap,
            Err(e) => {
                say!("no 10-bit swap chain ({e}): 8-bit");
                desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
                factory.CreateSwapChainForComposition(&gpu.device, &desc, None).context("create the picture's swap chain")?
            }
        })
    }
}

/// A swap chain for a panel of the WinUI 3 app; the app's thread hands it to the panel.
#[allow(dead_code)]
pub fn panel_chain(gpu: &Gpu, width: u32, height: u32) -> Result<IDXGISwapChain1> {
    say!("tearing: DXGI {} it", if tearing_supported(gpu) { "allows" } else { "doesn't allow" });
    picture_chain(gpu, width, height)
}

/// How the pictures presented lately reached the screen: whether the desktop's compositor drew
/// them or they were shown by themselves (independent flip or an overlay, which variable
/// refresh needs), and when each was shown, from the swap chain's own figures. A monitor that
/// varies its refresh shows pictures sent at an odd rate when they come; one at a fixed rate
/// only on its refreshes, so the gaps between them are whole refreshes.
///
/// It also times each picture's way through this program, from its frame's arrival (`Feed::frame`)
/// to `Present` returning (what the figures call the picture's age when handed to the display,
/// less the network), split into decoding (with any wait for the decoder), waiting for the draw
/// thread, and drawing and presenting; and, for a picture whose showing the swap chain reports,
/// from arrival and from `Present` to the refresh that showed it.
#[derive(Default)]
struct Cadence {
    /// The present count and the time it was shown (QPC ticks), for each picture shown.
    shown: Vec<(u32, i64)>,
    /// The latest pictures presented, for matching with what the swap chain says was shown.
    sent: std::collections::VecDeque<Sent>,
    /// Per picture, in ms: from arrival to `Present` returning, and its three parts.
    handoff: Vec<f64>,
    decoding: Vec<f64>,
    waiting: Vec<f64>,
    presenting: Vec<f64>,
    /// Per picture shown, in ms: from beginning to draw it, from its arrival, and from `Present`
    /// returning, to the refresh that showed it.
    to_screen: Vec<f64>,
    arrival_to_screen: Vec<f64>,
    present_to_screen: Vec<f64>,
    presents: u32,
    since: Option<Instant>,
    failed: bool,
}

/// One picture presented: its present count and, in QPC ticks, when its frame arrived (if
/// known), when its drawing began and when `Present` returned.
#[derive(Clone, Copy)]
struct Sent {
    count: u32,
    arrived: Option<i64>,
    drawn: i64,
    presented: i64,
}

/// Now, in QPC ticks.
fn qpc() -> i64 {
    let mut now = 0i64;
    // SAFETY: a plain query into a value that lives through it.
    let _ = unsafe { windows::Win32::System::Performance::QueryPerformanceCounter(&mut now) };
    now
}

/// QPC ticks a second, as an integer.
fn qpc_frequency_i64() -> i64 {
    static F: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *F.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: a plain query into a value that lives through it.
        let _ = unsafe { windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
        f.max(1)
    })
}

/// Current QPC counter and frequency in ticks/second, for Vsync-phase projection.
pub(crate) fn qpc_now_and_freq() -> (i64, i64) {
    (qpc(), qpc_frequency_i64())
}

/// Query DWM composition timing for `(qpc_vblank, refresh_period_us)` as a fallback when DXGI
/// `GetFrameStatistics` has not yet produced a `SyncQPCTime` (or to refine fractional refresh
/// periods such as 59.94 Hz).
pub(crate) fn dwm_vblank_timing() -> Option<(i64, u32)> {
    use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    let mut info = DWM_TIMING_INFO { cbSize: size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
    // SAFETY: `info` has `cbSize` set and lives through the call; a null HWND queries desktop composition.
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info).ok()? };
    let freq = qpc_frequency_i64();
    if info.qpcVBlank == 0 || freq <= 0 {
        return None;
    }
    let period_us = if info.qpcRefreshPeriod > 0 {
        let us = (u128::from(info.qpcRefreshPeriod) * 1_000_000) / (freq as u128);
        u32::try_from(us).ok().filter(|&p| (1_000..=100_000).contains(&p)).unwrap_or(0)
    } else {
        0
    };
    Some((info.qpcVBlank as i64, period_us))
}

/// Project a measured display Vsync timestamp (`sync_qpc`, from DXGI `GetFrameStatistics` or DWM)
/// onto the next upcoming display Vsync strictly after `now_qpc`, mapped onto the host's session
/// clock (`host_now_us`).
///
/// Returns `None` if inputs are uninitialized or `sync_qpc` is stale (> 2 s from `now_qpc`).
pub(crate) fn compute_next_vsync_host_us(
    sync_qpc: i64,
    now_qpc: i64,
    qpc_freq: i64,
    host_now_us: u64,
    period_us: u32,
) -> Option<u64> {
    const MAX_STALE_US: u128 = 2_000_000;
    if sync_qpc <= 0 || qpc_freq <= 0 || period_us == 0 || host_now_us == 0 {
        return None;
    }
    let period = u64::from(period_us);
    let freq = qpc_freq as u128;
    let rem_us = if sync_qpc <= now_qpc {
        let elapsed_ticks = (now_qpc as i128 - sync_qpc as i128) as u128;
        let elapsed_us = (elapsed_ticks * 1_000_000) / freq;
        if elapsed_us > MAX_STALE_US {
            return None;
        }
        period - ((elapsed_us as u64) % period)
    } else {
        let ahead_ticks = (sync_qpc as i128 - now_qpc as i128) as u128;
        let ahead_us = (ahead_ticks * 1_000_000) / freq;
        if ahead_us > MAX_STALE_US {
            return None;
        }
        let ahead = ahead_us as u64;
        if ahead == 0 {
            period
        } else {
            ((ahead - 1) % period) + 1
        }
    };
    Some(host_now_us.saturating_add(rem_us))
}

/// QPC ticks a second.
fn qpc_frequency() -> f64 {
    qpc_frequency_i64() as f64
}

/// An `Instant` of the past as QPC ticks (what `Instant` is made of on Windows, but not given out).
fn qpc_at(t: Instant) -> i64 {
    qpc() - (t.elapsed().as_secs_f64() * qpc_frequency()) as i64
}

/// QPC ticks between two times, in ms.
fn ms_between(from: i64, to: i64) -> f64 {
    (to - from) as f64 * 1000.0 / qpc_frequency()
}

/// The median, 95th percentile and largest of some figures in ms, for the log.
fn spread(figures: &mut Vec<f64>) -> String {
    figures.sort_by(f64::total_cmp);
    let at = |q: f64| figures.get(((figures.len() as f64 - 1.0) * q).round() as usize).copied().unwrap_or(0.0);
    let line = format!("{:.2} / {:.2} / {:.2}", at(0.5), at(0.95), at(1.0));
    figures.clear();
    line
}

impl Cadence {
    /// Just after a present of `picture`, which began to be drawn at `drawn` (QPC ticks).
    fn sent(&mut self, swap: &IDXGISwapChain1, picture: Option<&Picture>, drawn: i64) {
        let presented = qpc();
        let arrived = picture.and_then(|p| p.arrived).map(qpc_at);
        let decoded = picture.map(|p| qpc_at(p.decoded));
        if let (Some(a), Some(d)) = (arrived, decoded) {
            self.handoff.push(ms_between(a, presented));
            self.decoding.push(ms_between(a, d));
            self.waiting.push(ms_between(d, drawn));
            self.presenting.push(ms_between(drawn, presented));
        }
        // SAFETY: a plain query.
        if let Ok(count) = unsafe { swap.GetLastPresentCount() } {
            self.sent.push_back(Sent { count, arrived, drawn, presented });
            while self.sent.len() > 64 {
                self.sent.pop_front();
            }
        }
    }

    /// After a present: record the already-queried swap chain frame statistics.
    fn note_result(&mut self, result: windows::core::Result<DXGI_FRAME_STATISTICS>) {
        self.presents += 1;
        self.since.get_or_insert_with(Instant::now);
        match result {
            Ok(stats) if stats.SyncQPCTime != 0 => {
                if self.shown.last().is_none_or(|l| l.0 != stats.PresentCount) {
                    self.shown.push((stats.PresentCount, stats.SyncQPCTime));
                    if let Some(sent) = self.sent.iter().find(|s| s.count == stats.PresentCount) {
                        self.to_screen.push(ms_between(sent.drawn, stats.SyncQPCTime));
                        self.present_to_screen.push(ms_between(sent.presented, stats.SyncQPCTime));
                        if let Some(a) = sent.arrived {
                            self.arrival_to_screen.push(ms_between(a, stats.SyncQPCTime));
                        }
                    }
                }
            }
            Ok(_) => {}
            // The figures start again (the first present, a mode change): no gap across it.
            Err(e) if e.code() == DXGI_ERROR_FRAME_STATISTICS_DISJOINT => self.shown.clear(),
            Err(e) => {
                if !self.failed {
                    say!("presenting: no frame statistics from the swap chain ({e})");
                    self.failed = true;
                }
            }
        }
    }

    /// Every few seconds: a line for the log, and start again. (The gaps are only worth
    /// anything for a picture shown by itself: for one drawn by the compositor they are the
    /// times of presenting, not of showing. `monitor::watch_vblanks` is what to go by.)
    fn report(&mut self, swap: &IDXGISwapChain1, size: (u32, u32), refresh_hz: u32, tearing: bool) -> Option<String> {
        if self.since.is_none_or(|s| s.elapsed() < Duration::from_secs(5)) {
            return None;
        }
        let seconds = self.since.take().unwrap().elapsed().as_secs_f64();
        // SAFETY: plain queries.
        let (mode, frequency) = unsafe {
            let mut media = DXGI_FRAME_STATISTICS_MEDIA::default();
            let mode = match swap.cast::<IDXGISwapChainMedia>().and_then(|m| m.GetFrameStatisticsMedia(&mut media)) {
                Ok(()) => match media.CompositionMode {
                    DXGI_FRAME_PRESENTATION_MODE_COMPOSED => "drawn by the desktop's compositor".to_owned(),
                    DXGI_FRAME_PRESENTATION_MODE_OVERLAY => "shown by itself (independent flip or an overlay)".to_owned(),
                    DXGI_FRAME_PRESENTATION_MODE_NONE => "not shown".to_owned(),
                    other => format!("composition failed ({})", other.0),
                },
                Err(e) => format!("composition not known ({e})"),
            };
            let mut f = 0i64;
            let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f);
            (mode, f.max(1) as f64)
        };
        // The gaps between pictures shown one after another, and how many of them are whole
        // refreshes of the display (within half a millisecond).
        let gaps: Vec<f64> = self.shown.windows(2).filter(|w| w[1].0 == w[0].0 + 1).map(|w| (w[1].1 - w[0].1) as f64 / frequency * 1000.0).collect();
        let period = if refresh_hz > 0 { 1000.0 / refresh_hz as f64 } else { 0.0 };
        let whole = gaps.iter().filter(|g| period > 0.0 && ((**g / period).round() * period - **g).abs() < 0.5).count();
        let mean = if gaps.is_empty() { 0.0 } else { gaps.iter().sum::<f64>() / gaps.len() as f64 };
        // From beginning to draw the picture, from its arrival and from `Present` to its being on
        // the screen (meaningful for a picture shown by itself, as the gaps are). Not with
        // tearing: a picture flipped in the middle of a refresh is timed from the refresh before
        // it, so the figure comes out below nothing.
        let to_screen = if tearing || self.to_screen.is_empty() {
            self.to_screen.clear();
            self.arrival_to_screen.clear();
            self.present_to_screen.clear();
            String::new()
        } else {
            let n = self.to_screen.len();
            format!(
                "; to the screen (median / 95th percentile / most, ms, {n} pictures): from drawing {}, from arrival {}, from Present {}",
                spread(&mut self.to_screen),
                spread(&mut self.arrival_to_screen),
                spread(&mut self.present_to_screen)
            )
        };
        // Each picture's way through this program, whether or not its showing was reported.
        let handoff = if self.handoff.is_empty() {
            String::new()
        } else {
            let n = self.handoff.len();
            format!(
                "; from arrival to Present returning (median / 95th percentile / most, ms, {n} pictures) {}: decoding {}, waiting for the draw thread {}, drawing and presenting {}",
                spread(&mut self.handoff),
                spread(&mut self.decoding),
                spread(&mut self.waiting),
                spread(&mut self.presenting)
            )
        };
        let line = format!(
            "{} presented in {seconds:.1} s{} into {}x{}, {mode}; {} gaps between pictures shown, {mean:.2} ms on average, {} of them whole refreshes of {period:.2} ms{handoff}{to_screen}",
            self.presents,
            if tearing { " with tearing allowed" } else { " at the display's refresh" },
            size.0,
            size.1,
            gaps.len(),
            whole,
        );
        self.shown.clear();
        self.presents = 0;
        Some(line)
    }
}

/// The light of the picture and of the screen: whether the stream is HDR, where its SDR white
/// and brightest sit, and this screen's (what an HDR screen fits it to), in nits.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Colour {
    hdr: bool,
    white: f32,
    peak: f32,
    here_white: f32,
    here_peak: f32,
}

impl Default for Colour {
    fn default() -> Self {
        Self { hdr: false, white: 203.0, peak: 1000.0, here_white: crate::gpu::USUAL_SDR_WHITE, here_peak: 1000.0 }
    }
}

impl Colour {
    fn of(session: Option<&crate::stream::Shared>, scene: &Scene) -> Self {
        let mut c = Self::default();
        let bits = |b: u32| (b != 0).then(|| f32::from_bits(b));
        if let Some(w) = bits(scene.screen_white.load(Ordering::Relaxed)) {
            c.here_white = w.max(1.0);
        }
        if let Some(p) = bits(scene.screen_peak.load(Ordering::Relaxed)) {
            c.here_peak = p.max(c.here_white);
        }
        if let Some(s) = session {
            c.hdr = s.hdr.load(Ordering::Relaxed);
            c.white = s.sdr_white.load(Ordering::Relaxed).max(1) as f32;
            c.peak = (s.peak.load(Ordering::Relaxed) as f32).max(c.white);
        }
        c
    }
}

/// The views' formats of a decoder's texture, and its chroma subsampling (`Planes::sub`).
fn plane_formats(format: DXGI_FORMAT) -> Result<(DXGI_FORMAT, DXGI_FORMAT, (u32, u32))> {
    Ok(match format {
        DXGI_FORMAT_P010 => (DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM, (2, 2)),
        DXGI_FORMAT_NV12 => (DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM, (2, 2)),
        // 4:4:4: one packed texture, viewed twice (the shader reads `luma`).
        DXGI_FORMAT_Y410 => (DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, (1, 1)),
        DXGI_FORMAT_AYUV => (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, (1, 1)),
        other => bail!("the decoder's pictures are format {}, which isn't drawn yet", other.0),
    })
}

impl Drawer {
    fn new(gpu: Gpu, surface: Surface) -> Result<Self> {
        // SAFETY: Direct3D and DXGI calls on interfaces held here, with structures that live
        // through each call.
        unsafe {
            let mut full = None::<Presenter>;
            let mut video_comp = None::<VideoComp>;
            let (swap, layers) = match surface {
                Surface::Panel(swap) => (swap, None),
                Surface::Video(hwnd) => {
                    let mut client = windows::Win32::Foundation::RECT::default();
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut client);
                    let (width, height) = (client.right.max(8) as u32, client.bottom.max(8) as u32);
                    let swap = picture_chain(&gpu, width, height)?;
                    let dcomp: IDCompositionDevice = DCompositionCreateDevice(&gpu.device.cast::<IDXGIDevice>()?).context("no DirectComposition")?;
                    let target = dcomp.CreateTargetForHwnd(hwnd, true).context("a composition target for the video underlay")?;
                    let (root, video_visual) = (dcomp.CreateVisual()?, dcomp.CreateVisual()?);
                    video_visual.SetContent(&swap)?;
                    root.AddVisual(&video_visual, false, None)?;
                    target.SetRoot(&root)?;
                    dcomp.Commit()?;
                    video_comp = Some(VideoComp { dcomp, _target: target, _root: root, video_visual });
                    say!("video: DirectComposition picture layer under the GPUI window");
                    (swap, None)
                }
                Surface::Window(hwnd) => {
                    let factory: IDXGIFactory2 = gpu.device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
                    let mut client = windows::Win32::Foundation::RECT::default();
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut client);
                    let (width, height) = (client.right.max(8) as u32, client.bottom.max(8) as u32);
                    let swap = picture_chain(&gpu, width, height)?;
                    // The interface's: Direct2D's own format, transparent where nothing is drawn.
                    let ui_desc = DXGI_SWAP_CHAIN_DESC1 {
                        Width: width,
                        Height: height,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                        BufferCount: 2,
                        Scaling: DXGI_SCALING_STRETCH,
                        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                        Flags: 0,
                        ..Default::default()
                    };
                    let ui_swap = factory.CreateSwapChainForComposition(&gpu.device, &ui_desc, None).context("create the interface's swap chain")?;
                    let dcomp: IDCompositionDevice = DCompositionCreateDevice(&gpu.device.cast::<IDXGIDevice>()?).context("no DirectComposition")?;
                    let target = dcomp.CreateTargetForHwnd(hwnd, true).context("a composition target for the window")?;
                    let (root, video_visual, ui_visual) = (dcomp.CreateVisual()?, dcomp.CreateVisual()?, dcomp.CreateVisual()?);
                    video_visual.SetContent(&swap)?;
                    ui_visual.SetContent(&ui_swap)?;
                    root.AddVisual(&video_visual, false, None)?;
                    root.AddVisual(&ui_visual, true, &video_visual)?;
                    target.SetRoot(&root)?;
                    dcomp.Commit()?;
                    let painter = Painter::new(&gpu.device)?;
                    say!("interface: Direct2D on the same device, in a layer of its own over the picture's; text in {}", painter.family());
                    (swap, Some(Layers { painter, ui_swap, ui_target: None, dcomp, _target: target, video_visual: Some(video_visual), root, ui_visual, ui_on: true }))
                }
                Surface::Full(hwnd, with_ui) => {
                    let presenting = Gpu::presenter()?;
                    let factory: IDXGIFactory2 = presenting.device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
                    let mut client = windows::Win32::Foundation::RECT::default();
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut client);
                    let (width, height) = (client.right.max(8) as u32, client.bottom.max(8) as u32);
                    let tears = tearing_supported(&gpu);
                    // 10-bit, as the stream is: measured to vary the refresh as 8-bit does, in sRGB
                    // and in PQ, while the window has the keyboard. (REMOTEMAN_FULL_FORMAT=8: 8-bit,
                    // for measuring.)
                    let eight = std::env::var("REMOTEMAN_FULL_FORMAT").as_deref() == Ok("8");
                    let mut desc = DXGI_SWAP_CHAIN_DESC1 {
                        Width: width,
                        Height: height,
                        Format: if eight { DXGI_FORMAT_B8G8R8A8_UNORM } else { DXGI_FORMAT_R10G10B10A2_UNORM },
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                        BufferCount: 2,
                        Scaling: DXGI_SCALING_STRETCH,
                        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                        Flags: (WAITABLE.0 | if tears { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 } else { 0 }) as u32,
                        ..Default::default()
                    };
                    let swap = match factory.CreateSwapChainForHwnd(&presenting.device, hwnd, &desc, None, None) {
                        Ok(swap) => swap,
                        Err(e) => {
                            say!("no 10-bit swap chain for the window ({e}): 8-bit");
                            desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
                            factory.CreateSwapChainForHwnd(&presenting.device, hwnd, &desc, None, None).context("create the full-screen swap chain")?
                        }
                    };
                    // Alt+Enter is no business of DXGI's here.
                    let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
                    full = Some(Presenter::stage(&gpu, presenting, width, height, desc.Format)?);
                    if with_ui {
                        let factory: IDXGIFactory2 = gpu.device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
                        let ui_desc = DXGI_SWAP_CHAIN_DESC1 {
                            Width: width,
                            Height: height,
                            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                            BufferCount: 2,
                            Scaling: DXGI_SCALING_STRETCH,
                            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                            Flags: 0,
                            ..Default::default()
                        };
                        let ui_swap = factory.CreateSwapChainForComposition(&gpu.device, &ui_desc, None).context("create the interface's swap chain")?;
                        let dcomp: IDCompositionDevice = DCompositionCreateDevice(&gpu.device.cast::<IDXGIDevice>()?).context("no DirectComposition")?;
                        let target = dcomp.CreateTargetForHwnd(hwnd, true).context("a composition target for the window")?;
                        let (root, ui_visual) = (dcomp.CreateVisual()?, dcomp.CreateVisual()?);
                        ui_visual.SetContent(&ui_swap)?;
                        // The interface's layer is hung on once there is something to show.
                        target.SetRoot(&root)?;
                        dcomp.Commit()?;
                        let painter = Painter::new(&gpu.device)?;
                        say!("full screen: the picture in the window's own swap chain (HWND, flip model{}), the interface in a layer over it only while it shows something", if tears { ", tearing allowed" } else { ", DXGI doesn't allow tearing" });
                        (swap, Some(Layers { painter, ui_swap, ui_target: None, dcomp, _target: target, video_visual: None, root, ui_visual, ui_on: false }))
                    } else {
                        say!("full screen: the picture in the window's own swap chain (HWND, flip model{}), GPUI overlay on demand", if tears { ", tearing allowed" } else { ", DXGI doesn't allow tearing" });
                        (swap, None)
                    }
                }
            };
            let now = swap.GetDesc1()?;
            let fifo = std::env::var("REMOTEMAN_PRESENT").as_deref() == Ok("fifo");
            let room = if now.Flags & WAITABLE.0 as u32 != 0 {
                let latency: IDXGISwapChain2 = swap.cast()?;
                latency.SetMaximumFrameLatency(1)?;
                let room = latency.GetFrameLatencyWaitableObject();
                anyhow::ensure!(!room.is_invalid(), "the swap chain has nothing to wait on");
                room
            } else {
                // (A swap chain made without the waitable object, for measuring: presenting
                // waits instead.)
                HANDLE::default()
            };

            let (vs_code, ps_code) = (compile(windows::core::s!("vs"), windows::core::s!("vs_5_0"))?, compile(windows::core::s!("ps"), windows::core::s!("ps_5_0"))?);
            let (mut vs, mut ps, mut sampler, mut constants) = (None, None, None, None);
            gpu.device.CreateVertexShader(&vs_code, None, Some(&mut vs))?;
            gpu.device.CreatePixelShader(&ps_code, None, Some(&mut ps))?;
            let s = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            gpu.device.CreateSamplerState(&s, Some(&mut sampler))?;
            let c = D3D11_BUFFER_DESC { ByteWidth: PICTURE_CONSTANTS as u32 * 4, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            gpu.device.CreateBuffer(&c, None, Some(&mut constants))?;
            let pointer = PointerPass::new(&gpu.device)?;
            let flags = DXGI_SWAP_CHAIN_FLAG(now.Flags as i32);
            let tears = flags.0 & DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 != 0;
            say!(
                "swap chain: {}x{}, {}, flip model{}{}",
                now.Width,
                now.Height,
                if now.Format == DXGI_FORMAT_R10G10B10A2_UNORM { "10 bits a channel" } else { "8 bits a channel" },
                if layers.is_none() { ", in the app's panel" } else { "" },
                if tears { ", may tear" } else { "" }
            );
            Ok(Self {
                gpu,
                swap,
                room,
                target: None,
                size: (now.Width, now.Height),
                vs: vs.context("no vertex shader")?,
                ps: ps.context("no pixel shader")?,
                sampler: sampler.context("no sampler")?,
                constants: constants.context("no constant buffer")?,
                views: HashMap::new(),
                copying: false,
                own: None,
                shown: None,
                layers,
                video_comp,
                clip: None,
                scale: (1.0, 1.0),
                pq: false,
                flags,
                tears,
                fifo,
                cadence: Cadence::default(),
                presenter: full,
                pointer,
            })
        }
    }

    /// Views on one slice of a P010 or NV12 array texture.
    fn planes_of(&self, texture: &ID3D11Texture2D, slice: u32, format: DXGI_FORMAT) -> Result<Planes> {
        let (luma, chroma, sub) = plane_formats(format)?;
        let view = |format| -> Result<ID3D11ShaderResourceView> {
            let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2DArray: D3D11_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 1, FirstArraySlice: slice, ArraySize: 1 } },
            };
            let mut view = None;
            // SAFETY: the description lives through the call.
            unsafe { self.gpu.device.CreateShaderResourceView(texture, Some(&desc), Some(&mut view))? };
            view.context("no view")
        };
        Ok(Planes { luma: view(luma)?, chroma: view(chroma)?, cr: None, sub })
    }

    /// What the shader should read for this picture: the decoder's own slice, or a copy of it.
    fn planes(&mut self, picture: &Picture) -> Result<(Planes, D3D11_TEXTURE2D_DESC)> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the out pointer is valid.
        unsafe { picture.texture.GetDesc(&mut desc) };
        if let Some((cb, cr)) = &picture.chroma {
            // Decoded on the CPU: two plain textures, made for sampling.
            let key = (picture.texture.as_raw() as usize, 0);
            if let Some(planes) = self.views.get(&key) {
                return Ok((planes.clone(), desc));
            }
            let view = |texture: &ID3D11Texture2D, format| -> Result<ID3D11ShaderResourceView> {
                let d = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2DArray: D3D11_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 1, FirstArraySlice: 0, ArraySize: 1 } },
                };
                let mut view = None;
                // SAFETY: the description lives through the call.
                unsafe { self.gpu.device.CreateShaderResourceView(texture, Some(&d), Some(&mut view))? };
                view.context("no view")
            };
            // The chroma is half the size (4:2:0, rounded up) or the same (4:4:4, from the CPU
            // or NVDEC).
            let mut cd = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: the out pointer is valid.
            unsafe { cb.GetDesc(&mut cd) };
            let sub = (if cd.Width < desc.Width { 2 } else { 1 }, if cd.Height < desc.Height { 2 } else { 1 });
            // Three plain textures, of one format (R16 or R8).
            let planes = if picture.semi {
                // Cb and Cr interleaved in one texture: the shader reads both from it.
                Planes { luma: view(&picture.texture, desc.Format)?, chroma: view(cb, DXGI_FORMAT_R16G16_UNORM)?, cr: None, sub }
            } else {
                Planes { luma: view(&picture.texture, desc.Format)?, chroma: view(cb, desc.Format)?, cr: Some(view(cr, desc.Format)?), sub }
            };
            if self.views.len() > 16 {
                self.views.clear();
            }
            self.views.insert(key, planes.clone());
            return Ok((planes, desc));
        }
        if !self.copying {
            let key = (picture.texture.as_raw() as usize, picture.slice);
            if let Some(planes) = self.views.get(&key) {
                return Ok((planes.clone(), desc));
            }
            let made = if desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0 { self.planes_of(&picture.texture, picture.slice, desc.Format) } else { Err(anyhow::anyhow!("not made for sampling")) };
            match made {
                Ok(planes) => {
                    if self.views.is_empty() {
                        say!("drawing: the decoder's own textures are sampled (an array of {}, {}x{}), no copy", desc.ArraySize, desc.Width, desc.Height);
                    }
                    // A new stream brings a new texture; the old one's views are no use then.
                    if self.views.keys().any(|(texture, _)| *texture != key.0) {
                        self.views.clear();
                    }
                    self.views.insert(key, planes.clone());
                    return Ok((planes, desc));
                }
                Err(e) => {
                    say!("drawing: the decoder's textures can't be sampled ({e:#}): one copy on the GPU a picture");
                    self.copying = true;
                    self.views.clear();
                }
            }
        }
        let want = (desc.Width, desc.Height, desc.Format);
        if self.own.as_ref().is_none_or(|(_, _, have)| *have != want) {
            let d = D3D11_TEXTURE2D_DESC { ArraySize: 1, MipLevels: 1, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, CPUAccessFlags: 0, MiscFlags: 0, ..desc };
            let mut texture = None;
            // SAFETY: the description lives through the call.
            unsafe { self.gpu.device.CreateTexture2D(&d, None, Some(&mut texture)).context("a texture to copy pictures into")? };
            let texture = texture.context("no texture")?;
            let planes = self.planes_of(&texture, 0, desc.Format)?;
            self.own = Some((texture, planes, want));
        }
        let (texture, planes, _) = self.own.as_ref().unwrap();
        // The whole slice, both planes, GPU to GPU.
        // SAFETY: both textures are alive and of one size and format.
        unsafe { self.gpu.context.CopySubresourceRegion(texture, 0, 0, 0, 0, &picture.texture, picture.slice, None) };
        Ok((planes.clone(), desc))
    }

    /// Follow the window's size.
    fn resize(&mut self, to: (u32, u32)) -> Result<bool> {
        if to == self.size || to.0 == 0 || to.1 == 0 {
            return Ok(false);
        }
        // Nothing may hold the old buffers while they are replaced.
        self.target = None;
        if let Some(layers) = &mut self.layers {
            layers.ui_target = None;
        }
        // SAFETY: calls on interfaces we hold.
        unsafe {
            self.gpu.context.OMSetRenderTargets(None, None);
            self.swap.ResizeBuffers(0, to.0, to.1, DXGI_FORMAT_UNKNOWN, self.flags).context("resize the swap chain")?;
            if let Some(p) = self.presenter.take() {
                let format = self.swap.GetDesc1()?.Format;
                self.presenter = Some(Presenter::stage(&self.gpu, p.gpu, to.0, to.1, format)?);
            }
            if let Some(layers) = &self.layers {
                layers.ui_swap.ResizeBuffers(0, to.0, to.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0)).context("resize the interface's swap chain")?;
            }
        }
        self.size = to;
        Ok(true)
    }

    /// A panel's swap chain is in the app's units: undo its scale, so a pixel is a pixel.
    fn set_scale(&mut self, scale: (f32, f32)) -> Result<()> {
        if self.layers.is_some() || self.video_comp.is_some() || self.presenter.is_some() || scale == self.scale || scale.0 <= 0.0 || scale.1 <= 0.0 {
            return Ok(());
        }
        self.scale = scale;
        let m = DXGI_MATRIX_3X2_F { _11: 1.0 / scale.0, _22: 1.0 / scale.1, ..Default::default() };
        // SAFETY: a call on the swap chain with a matrix that lives through it.
        unsafe { self.swap.cast::<IDXGISwapChain2>()?.SetMatrixTransform(&m).context("set the panel's scale")? };
        Ok(())
    }

    /// The swap chain's colour space: PQ BT.2020 for an HDR stream on an HDR screen, sRGB else.
    fn set_pq(&mut self, pq: bool) {
        if pq == self.pq {
            return;
        }
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020};
        let space = if pq { DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 } else { DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709 };
        // SAFETY: calls on the swap chain.
        let done = unsafe {
            self.swap.cast::<IDXGISwapChain3>().and_then(|s3| {
                let support = s3.CheckColorSpaceSupport(space)?;
                if support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 == 0 {
                    return Err(windows::core::Error::new(windows::core::HRESULT(-1), "not supported for presenting"));
                }
                s3.SetColorSpace1(space)
            })
        };
        let ok = done.is_ok();
        match done {
            Ok(()) => say!("swap chain: {}", if pq { "PQ BT.2020 (HDR10)" } else { "sRGB" }),
            Err(e) => say!("swap chain: no {} colour space ({e}); tone-mapped to SDR instead", if pq { "PQ" } else { "sRGB" }),
        }
        self.pq = pq && ok;
    }

    /// Draw the interface into its layer's back buffer.
    fn paint(&mut self, frame: &crate::ui::Frame) -> Result<()> {
        let Some(layers) = &mut self.layers else { return Ok(()) };
        if layers.ui_target.is_none() {
            // SAFETY: a call on the swap chain; with the flip model, buffer 0 is always the
            // one being drawn, so what is made on it lasts until the size changes.
            let back: IDXGISurface = unsafe { layers.ui_swap.GetBuffer(0)? };
            layers.ui_target = Some(layers.painter.target(&back)?);
        }
        let bitmap = layers.ui_target.clone().unwrap();
        layers.painter.paint(&bitmap, frame)
    }

    /// Show the picture's layer in this part of the window only (in pixels), or not at all.
    fn place_video(&mut self, area: Option<(i32, i32, i32, i32)>) -> Result<()> {
        if self.clip != Some(area) {
            self.clip = Some(area);
            let (dcomp, video_visual) = match (&self.layers, &self.video_comp) {
                (Some(layers), _) => match &layers.video_visual {
                    Some(v) => (&layers.dcomp, v),
                    None => return Ok(()),
                },
                (None, Some(vc)) => (&vc.dcomp, &vc.video_visual),
                (None, None) => return Ok(()),
            };
            let (x, y, w, h) = area.unwrap_or((0, 0, 0, 0));
            let r = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F { left: x as f32, top: y as f32, right: (x + w) as f32, bottom: (y + h) as f32 };
            // SAFETY: calls on interfaces held here; the rectangle lives through the call.
            unsafe {
                video_visual.SetClip2(&r)?;
                dcomp.Commit()?;
            }
        }
        Ok(())
    }

    /// In full screen: hang the interface's layer over the picture while it shows something,
    /// and take it away while it shows nothing (the picture can then be shown by itself).
    fn show_interface(&mut self, on: bool) -> Result<()> {
        let Some(layers) = &mut self.layers else { return Ok(()) };
        if layers.video_visual.is_some() || layers.ui_on == on {
            return Ok(());
        }
        layers.ui_on = on;
        say!("full screen: the interface's layer {}", if on { "hung over the picture" } else { "taken away" });
        // SAFETY: calls on interfaces held here.
        unsafe {
            if on {
                layers.root.AddVisual(&layers.ui_visual, true, None)?;
            } else {
                layers.root.RemoveVisual(&layers.ui_visual)?;
            }
            layers.dcomp.Commit()?;
        }
        Ok(())
    }

    /// Draw the picture's back buffer: black, and the picture (if there is one and somewhere
    /// for it to go) as large as fits `video` with its shape kept.
    fn draw(&mut self, picture: Option<&Picture>, video: Option<(i32, i32, i32, i32)>, colour: Colour, pointer: Option<&PointerAt>) -> Result<()> {
        let planes = match (picture, video) {
            (Some(picture), Some(_)) => Some((self.planes(picture)?, picture)),
            _ => None,
        };
        let pointer = pointer.and_then(|p| Some((p, self.pointer.shape(&self.gpu.device, &p.shape)?)));
        // SAFETY: Direct3D calls on interfaces held here; everything bound outlives the draw.
        unsafe {
            if self.target.is_none() {
                // Full screen's picture is drawn into its stage; anyone else's into the back buffer.
                let back: ID3D11Texture2D = match &self.presenter {
                    Some(p) => p.stage.clone(),
                    None => self.swap.GetBuffer(0)?,
                };
                let mut target = None;
                self.gpu.device.CreateRenderTargetView(&back, None, Some(&mut target))?;
                self.target = target;
            }
            let stage_guard = match &self.presenter {
                Some(p) => Some(KeyedMutexGuard::acquire(&p.stage_lock, 0, 1000, "the stage's turn to be drawn")?),
                None => None,
            };
            let target = self.target.clone().context("no render target")?;
            let ctx = &self.gpu.context;
            // Everything is set each time: the flip model unbinds the back buffer at every
            // present, and Direct2D leaves the context as it pleases.
            ctx.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            ctx.OMSetDepthStencilState(None, 0);
            ctx.OMSetBlendState(None, None, u32::MAX);
            ctx.RSSetState(None);
            ctx.ClearRenderTargetView(&target, &[0.0, 0.0, 0.0, 1.0]);
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs, None);
            ctx.GSSetShader(None, None);
            ctx.HSSetShader(None, None);
            ctx.DSSetShader(None, None);
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            if let (Some(((planes, desc), picture)), Some(area)) = (planes, video) {
                // P010 keeps its 10 bits at the top of 16: a normalised sample times 65535/64 is
                // the 10-bit code. A picture decoded on the CPU has them at the bottom (R16), or
                // 8 bits (R8).
                let (scale, black, yrange, mid, crange) = match desc.Format {
                    DXGI_FORMAT_P010 => (65535.0 / 64.0, 64.0, 876.0, 512.0, 896.0),
                    DXGI_FORMAT_R16_UNORM if picture.msb => (65535.0 / 64.0, 64.0, 876.0, 512.0, 896.0),
                    DXGI_FORMAT_R16_UNORM => (65535.0, 64.0, 876.0, 512.0, 896.0),
                    DXGI_FORMAT_Y410 => (1023.0, 64.0, 876.0, 512.0, 896.0),
                    _ => (255.0, 16.0, 219.0, 128.0, 224.0),
                };
                let [last_x, last_y, chroma_x, chroma_y] = sample_limits((picture.width, picture.height), (desc.Width, desc.Height), planes.sub);
                let (tw, th) = (desc.Width as f32, desc.Height as f32);
                let (vw, vh) = (picture.width as f32, picture.height as f32);
                let Colour { hdr, white, peak, here_white, here_peak } = colour;
                let mode = if !hdr { 0.0 } else if self.pq { 1.0 } else { 2.0 };
                let layout = match desc.Format { DXGI_FORMAT_Y410 => 1.0, DXGI_FORMAT_AYUV => 2.0, _ => 0.0 };
                let planar = if planes.cr.is_some() { 1.0 } else { 0.0 };
                // The shader's `Picture`, padded to whole registers of four.
                let constants: [f32; PICTURE_CONSTANTS] = [vw / tw, vh / th, last_x, last_y, scale, black, yrange, mid, crange, mode, white, peak, planar, here_white, here_peak, layout, chroma_x, chroma_y, 0.0, 0.0];
                ctx.UpdateSubresource(&self.constants, 0, None, constants.as_ptr() as *const _, 0, 0);
                let (ax, ay, aw, ah) = (area.0 as f32, area.1 as f32, area.2 as f32, area.3 as f32);
                let fit = (aw / vw).min(ah / vh);
                let (dw, dh) = (vw * fit, vh * fit);
                let viewport = D3D11_VIEWPORT { TopLeftX: (ax + (aw - dw) / 2.0).floor(), TopLeftY: (ay + (ah - dh) / 2.0).floor(), Width: dw, Height: dh, MinDepth: 0.0, MaxDepth: 1.0 };
                ctx.RSSetViewports(Some(&[viewport]));
                ctx.PSSetShader(&self.ps, None);
                ctx.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
                ctx.PSSetShaderResources(0, Some(&[Some(planes.luma), Some(planes.chroma), planes.cr]));
                ctx.Draw(3, 0);
                // Let go of the slice, so the decoder may write to it again when its turn comes.
                ctx.PSSetShaderResources(0, Some(&[None, None, None]));
                if let Some((pointer, shape)) = &pointer {
                    self.draw_pointer(pointer, shape, &viewport, (vw, vh), here_white);
                }
            }
            // Direct2D draws with the same context: leave nothing of ours bound to it.
            ctx.OMSetRenderTargets(None, None);
            if let Some(guard) = stage_guard {
                guard.release_as(1)?;
            }
        }
        Ok(())
    }

    /// The computer's cursor over the picture just drawn through `picture` (its place in the
    /// back buffer; `size`, its pixels): the shape's quad, scaled as the picture is, its hot spot
    /// where the computer says, cut to the picture and blended over it; in PQ at this screen's
    /// SDR white when the swap chain is HDR. Part of the same frame as the picture, so the two
    /// reach the screen together, whatever the presenting.
    fn draw_pointer(&self, p: &PointerAt, shape: &ID3D11ShaderResourceView, picture: &D3D11_VIEWPORT, size: (f32, f32), here_white: f32) {
        let fit = picture.Width / size.0.max(1.0);
        let x = (picture.TopLeftX + p.at.0 * picture.Width - p.shape.hot_x as f32 * fit).round();
        let y = (picture.TopLeftY + p.at.1 * picture.Height - p.shape.hot_y as f32 * fit).round();
        let quad = D3D11_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: p.shape.width as f32 * fit, Height: p.shape.height as f32 * fit, MinDepth: 0.0, MaxDepth: 1.0 };
        let cut = windows::Win32::Foundation::RECT {
            left: picture.TopLeftX as i32,
            top: picture.TopLeftY as i32,
            right: (picture.TopLeftX + picture.Width).ceil() as i32,
            bottom: (picture.TopLeftY + picture.Height).ceil() as i32,
        };
        let constants: [f32; 4] = [if self.pq { 1.0 } else { 0.0 }, here_white, 0.0, 0.0];
        let ctx = &self.gpu.context;
        // SAFETY: Direct3D calls on interfaces held here; what is bound is unbound again (the
        // texture) or put back to the defaults the picture's pass sets anyway.
        unsafe {
            ctx.UpdateSubresource(&self.pointer.constants, 0, None, constants.as_ptr() as *const _, 0, 0);
            ctx.RSSetState(&self.pointer.cut);
            ctx.RSSetScissorRects(Some(&[cut]));
            ctx.RSSetViewports(Some(&[quad]));
            ctx.OMSetBlendState(&self.pointer.blend, None, u32::MAX);
            ctx.PSSetShader(&self.pointer.ps, None);
            ctx.PSSetConstantBuffers(1, Some(&[Some(self.pointer.constants.clone())]));
            ctx.PSSetShaderResources(3, Some(&[Some(shape.clone())]));
            ctx.Draw(3, 0);
            ctx.PSSetShaderResources(3, Some(&[None]));
            ctx.OMSetBlendState(None, None, u32::MAX);
            ctx.RSSetState(None);
        }
    }

    /// A swap chain's back buffer copied down: its size and its pixels as they lie in memory.
    fn read(&self, swap: &IDXGISwapChain1) -> Result<(usize, usize, DXGI_FORMAT, Vec<u8>)> {
        // SAFETY: a call on the swap chain.
        self.read_texture(&unsafe { swap.GetBuffer::<ID3D11Texture2D>(0) }?)
    }

    /// The picture as it is about to be shown: the stage in full screen (it is the copied turn's
    /// until it has been copied), the back buffer otherwise.
    fn read_picture(&self) -> Result<(usize, usize, DXGI_FORMAT, Vec<u8>)> {
        match &self.presenter {
            Some(p) => {
                // SAFETY: the keyed mutex is acquired strictly (S_OK) and always released with key 1.
                let _guard = unsafe { KeyedMutexGuard::acquire(&p.stage_lock, 1, 1000, "read the stage")? };
                self.read_texture(&p.stage)
            }
            None => self.read(&self.swap),
        }
    }

    fn read_texture(&self, back: &ID3D11Texture2D) -> Result<(usize, usize, DXGI_FORMAT, Vec<u8>)> {
        // SAFETY: the staging texture is mapped for reading and unmapped again; rows are read
        // within the mapped pitch and height.
        unsafe {
            let back = back.clone();
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            back.GetDesc(&mut desc);
            let d = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, ..desc };
            let mut staging = None;
            self.gpu.device.CreateTexture2D(&d, None, Some(&mut staging))?;
            let staging = staging.context("no staging texture")?;
            self.gpu.context.CopyResource(&staging, &back);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.gpu.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let (w, h) = (desc.Width as usize, desc.Height as usize);
            let mut out = Vec::with_capacity(w * h * 4);
            for row in 0..h {
                out.extend_from_slice(std::slice::from_raw_parts((map.pData as *const u8).add(row * map.RowPitch as usize), w * 4));
            }
            self.gpu.context.Unmap(&staging, 0);
            Ok((w, h, desc.Format, out))
        }
    }

    /// The window as it is about to be shown, put together here as the compositor will: the
    /// picture where its layer shows (if `picture`), `backdrop` elsewhere, the interface over
    /// both. The only place pixels come to CPU memory.
    fn shot(&self, path: &std::path::Path, backdrop: crate::ui::Color, picture: bool) -> Result<()> {
        let under = if picture || self.layers.is_none() { Some(self.read_picture()?) } else { None };
        let (w, h, _, ui) = match &self.layers {
            Some(layers) => self.read(&layers.ui_swap)?,
            // A panel has no interface of ours over it: nothing on top.
            None => {
                let (w, h) = under.as_ref().map_or((1, 1), |u| (u.0, u.1));
                (w, h, DXGI_FORMAT_B8G8R8A8_UNORM, vec![0; w * h * 4])
            }
        };
        let clip = self.clip.flatten().unwrap_or((0, 0, 0, 0));
        let back = [(backdrop.0 * 255.0) as u8, (backdrop.1 * 255.0) as u8, (backdrop.2 * 255.0) as u8];
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let inside = (x as i32) >= clip.0 && (y as i32) >= clip.1 && (x as i32) < clip.0 + clip.2 && (y as i32) < clip.1 + clip.3;
                let below = match &under {
                    Some((vw, vh, format, px)) if inside && x < *vw && y < *vh => {
                        let j = (y * vw + x) * 4;
                        if *format == DXGI_FORMAT_R10G10B10A2_UNORM {
                            // Red in the low 10 bits, then green, then blue; the PNG gets the top 8.
                            let v = u32::from_le_bytes([px[j], px[j + 1], px[j + 2], px[j + 3]]);
                            [(v >> 2) as u8, (v >> 12) as u8, (v >> 22) as u8]
                        } else {
                            [px[j + 2], px[j + 1], px[j]]
                        }
                    }
                    _ => back,
                };
                // The interface's colours are already multiplied by its alpha.
                let keep = 255 - ui[i + 3] as u32;
                for (c, over) in [ui[i + 2], ui[i + 1], ui[i]].into_iter().enumerate() {
                    rgb.push((over as u32 + (below[c] as u32 * keep + 127) / 255).min(255) as u8);
                }
            }
        }
        crate::shot::save(path, w as u32, h as u32, &rgb)?;
        say!("shot: {} ({w}x{h}, the window's layers as they are about to be shown)", path.display());
        Ok(())
    }
}

/// Held by a draw thread while it draws. Every window's draw thread uses the one device's
/// one context, Direct2D included, and a drawing is many calls that set the context up and
/// then use it: two threads at it at once draw with each other's settings (seen as garbled
/// text in the first window as soon as a second display's window was drawing).
static DRAWING: std::sync::Mutex<()> = std::sync::Mutex::new(());

const WAITABLE: DXGI_SWAP_CHAIN_FLAG = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;

/// How long after the first picture `--shot` is taken: long enough for the host's content to
/// be up and moving.
const SHOT_AFTER: Duration = Duration::from_secs(4);

pub fn start(gpu: Gpu, scene: Arc<Scene>, hwnd: HWND, shot: Option<PathBuf>) -> Result<JoinHandle<()>> {
    let hwnd = hwnd.0 as isize;
    start_on(gpu, scene, move || Surface::Window(HWND(hwnd as *mut _)), shot)
}

/// The same for whatever surface `surface` makes on the draw thread.
pub fn start_on(gpu: Gpu, scene: Arc<Scene>, surface: impl FnOnce() -> Surface + Send + 'static, shot: Option<PathBuf>) -> Result<JoinHandle<()>> {
    Ok(std::thread::Builder::new().name("draw".into()).spawn(move || {
        if let Err(e) = run(gpu, &scene, surface(), shot) {
            // (The window going is how it ends; what fails after that is nothing.)
            if scene.quit.load(Ordering::Relaxed) || scene.stop_draw.load(Ordering::Relaxed) {
                return;
            }
            say!("drawing stopped: {e:#}");
            *scene.failed.lock().unwrap() = Some(format!("{e:#}"));
            scene.wake_window();
        }
    })?)
}

fn run(gpu: Gpu, scene: &Scene, surface: Surface, mut shot: Option<PathBuf>) -> Result<()> {
    let mut drawer = Drawer::new(gpu, surface)?;
    scene.tearing_allowed.store(tearing_supported(&drawer.gpu), Ordering::Relaxed);
    let mut first = None::<Instant>;
    let mut occluded = false;
    // Whether the swap chain has said it has room and nothing has been presented since.
    let mut room = false;
    let mut pokes = 0;
    // The interface that is in the sheet now, and the session whose picture is kept.
    let mut drawn = None::<Arc<crate::ui::Frame>>;
    let mut of = 0usize;
    let (mut drawn_colour, mut fitted) = (Colour::default(), None::<Colour>);
    let mut drawn_pointer = None::<PointerAt>;
    // For tests: where this thread's time goes, in microseconds: waiting for room, painting the
    // interface, drawing the picture, copying it to full screen's swap chain, presenting.
    let mut phases = [0u64; 5];
    // When the picture being presented began to be drawn (QPC ticks), for the cadence's line.
    let mut drawing_at = 0i64;
    let timed = |phase: &mut u64, began: Instant| *phase += began.elapsed().as_micros() as u64;
    // A picture held back, and since when; pictures in a row that found no room; the last
    // time one was held (see below, where it is held).
    let mut held = None::<Instant>;
    let (mut waited_in_a_row, mut last_hold) = (0u32, None::<Instant>);
    // With variable refresh: when the last flip was, and how many were held back so as not to
    // tear (for the log).
    let (mut last_flip, mut flips_held, mut held_last) = (None::<Instant>, 0u64, false);
    while !scene.quit.load(Ordering::Relaxed) && !scene.stop_draw.load(Ordering::Relaxed) {
        // A refresh: how long a held picture waits for a newer one.
        let period = Duration::from_micros(1_000_000 / scene.refresh_hz.load(Ordering::Relaxed).max(1) as u64);
        if !room && drawer.fifo {
            // Not for ever: a window that is covered may never be given room.
            let began = Instant::now();
            // SAFETY: the handle is the swap chain's and lives as long as it.
            let _ = unsafe { WaitForSingleObject(drawer.room, 100) };
            timed(&mut phases[0], began);
            room = true;
        }
        // Wait for a picture or a change to the interface, but not for ever: the window may
        // have changed size meanwhile.
        scene.wait(&mut pokes, held.map_or(Duration::from_millis(50), |since| period.saturating_sub(since.elapsed())));
        let session = scene.session.lock().unwrap().clone();
        let now_of = session.as_ref().map_or(0, |s| Arc::as_ptr(s) as usize);
        let mut changed = false;
        if now_of != of {
            // Another session, or none: the old one's picture and its decoder's textures go.
            of = now_of;
            drawer.shown = None;
            drawer.views.clear();
            scene.last_sync_qpc.store(0, Ordering::Relaxed);
            changed = true;
        }
        let fresh = session.as_ref().and_then(|s| s.picture.lock().unwrap().take());
        changed |= drawer.resize(unpack(scene.client_size.load(Ordering::Relaxed)))?;
        drawer.set_scale(crate::stream::unpack_scale(scene.panel_scale.load(Ordering::Relaxed)))?;
        let frame = scene.frame.lock().unwrap().clone();
        let mut painted = false;
        if let Some(frame) = &frame {
            let unpainted = drawer.layers.as_ref().is_some_and(|l| l.ui_target.is_none());
            if drawer.layers.is_some() && (unpainted || drawn.as_ref().is_none_or(|d| d.serial != frame.serial)) {
                let _alone = DRAWING.lock().unwrap();
                let began = Instant::now();
                drawer.paint(frame)?;
                timed(&mut phases[1], began);
                drawn = Some(frame.clone());
                painted = true;
            }
            drawer.show_interface(!frame.ops.is_empty())?;
        }
        // The picture's layer is there while a session is, where the interface leaves room.
        let whole = Some((0, 0, drawer.size.0 as i32, drawer.size.1 as i32));
        let video = frame.as_ref().map_or(whole, |f| f.video);
        let before = drawer.clip;
        drawer.place_video(if session.is_some() { video } else { None })?;
        changed |= drawer.clip != before;
        // How the picture's light is fitted to this screen: a change redraws it.
        let colour = Colour::of(session.as_deref(), scene);
        changed |= session.is_some() && colour != drawn_colour;
        drawn_colour = colour;
        // The computer's cursor over the picture (a captured pointer, in the app): a move, a new
        // shape, or its coming and going redraws the picture with it.
        let pointer = session.as_ref().and_then(|s| {
            let shape = scene.pointer.lock().unwrap().clone()?;
            (!s.cursor_gone.load(Ordering::Relaxed)).then(|| PointerAt { shape, at: *s.cursor_at.lock().unwrap() })
        });
        changed |= pointer != drawn_pointer;
        drawn_pointer = pointer.clone();
        let arrived = fresh.is_some();
        if let Some(picture) = fresh {
            drawer.shown = Some(picture);
        }
        // A held picture that no newer one came to replace is shown now.
        let new = arrived || held.is_some_and(|since| since.elapsed() >= period);
        if new {
            held = None;
        }
        // A picture of the window that was asked for, once what it should show is drawn.
        let wanted = scene.shot.lock().unwrap().as_ref().is_some_and(|(_, serial)| drawn.as_ref().is_some_and(|d| d.serial >= *serial));
        let early = new && shot.is_some() && first.is_some_and(|t| t.elapsed() >= SHOT_AFTER);
        // The picture's layer is drawn again for a new picture, a new size or place, and for
        // a saved picture of the window (what was presented is no longer there to be read).
        let draws = session.is_some() && (new || changed || wanted);
        if !draws && !painted && !wanted {
            continue;
        }
        // Room for the picture. Presented with the swap chain still holding the one before for
        // its refresh, a picture is shown a refresh after that one; and while the stream's
        // rate is the display's, every picture after it arrives the same way, each a whole
        // refresh late (measured on 60 and 144 Hz displays: present to screen one refresh,
        // every picture, after waiting for room). Presenting it later only moves the lock along,
        // so once three pictures in a row have waited, the one that waited is held for up to a
        // refresh: the next picture, which arrives into an empty queue, takes its place and is
        // shown at the refresh the held one would have had, and every one after it a refresh
        // sooner. One picture is not shown. If no newer one comes, the held one is shown after
        // all. Not when the wait was under a millisecond (a picture that close to a refresh
        // can't make it anyway), nor more than four times a second (a stream's jitter would
        // otherwise cost a picture each time).
        let vrr = scene.variable_refresh.load(Ordering::Relaxed);
        let gaming = scene.gaming_mode.load(Ordering::Relaxed);
        let tear = drawer.tears && (vrr || gaming);
        if draws && !drawer.fifo && !room {
            // SAFETY: the handle is the swap chain's and lives as long as it.
            let free = drawer.room.is_invalid() || unsafe { WaitForSingleObject(drawer.room, 0) } == WAIT_OBJECT_0;
            let mut waited = Duration::ZERO;
            let mut got_newer = false;
            if !free {
                let began = Instant::now();
                // Tearing / low-latency Gaming flips never stall for a full display refresh;
                // non-tearing paths bound the wait so a covered window cannot hang forever.
                let timeout_ms = if tear { 1 } else { 100 };
                // SAFETY: as above.
                let _ = unsafe { WaitForSingleObject(drawer.room, timeout_ms) };
                timed(&mut phases[0], began);
                waited = began.elapsed();
                // Newest-wins: if a fresher decoded picture arrived while waiting for swap chain
                // room, swap it in immediately so we never draw and present a stale frame.
                if let Some(ref s) = session
                    && let Some(newer) = s.picture.lock().unwrap().take()
                {
                    got_newer = true;
                    if drawer.shown.replace(newer).is_some() {
                        s.replaced.fetch_add(1, Ordering::Relaxed);
                        s.replaced_total.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            room = true;
            if arrived {
                waited_in_a_row = if free { 0 } else { waited_in_a_row + 1 };
            }
            let lock_threshold = if gaming { 2 } else { 3 };
            let locked = waited_in_a_row >= lock_threshold && last_hold.is_none_or(|t: Instant| t.elapsed() >= Duration::from_millis(250));
            if !free && !got_newer && arrived && locked && waited >= Duration::from_millis(1) && !tear && !painted && !wanted {
                held = Some(Instant::now());
                last_hold = held;
                waited_in_a_row = 0;
                continue;
            }
        }
        let picture = drawer.shown.take();
        // An HDR stream: fitted to the screen where it is HDR, tone-mapped where it isn't.
        drawer.set_pq(colour.hdr && scene.screen_hdr.load(Ordering::Relaxed));
        scene.hdr_shown.store(if !colour.hdr || session.is_none() { 0 } else if drawer.pq { 1 } else { 2 }, Ordering::Relaxed);
        if colour.hdr && drawer.pq && fitted != Some(colour) {
            fitted = Some(colour);
            say!(
                "HDR: the computer's SDR white ({:.0} nits) shown at this screen's ({:.0}); its brightest ({:.0}) {}",
                colour.white,
                colour.here_white,
                colour.peak,
                if colour.peak / colour.white > colour.here_peak / colour.here_white { format!("rolled off to fit under this screen's ({:.0})", colour.here_peak) } else { "fits on this screen".to_owned() }
            );
        }
        if draws {
            let _alone = DRAWING.lock().unwrap();
            let began = Instant::now();
            drawing_at = qpc();
            drawer.draw(picture.as_ref(), video, colour, pointer.as_ref())?;
            timed(&mut phases[2], began);
        }
        let backdrop = frame.as_ref().map_or(crate::ui::Color(0.0, 0.0, 0.0, 1.0), |f| f.backdrop);
        if early {
            if let Err(e) = drawer.shot(&shot.take().unwrap(), backdrop, draws) {
                say!("shot failed: {e:#}");
            }
        }
        if wanted {
            if let Some((path, _)) = scene.shot.lock().unwrap().take() {
                if let Err(e) = drawer.shot(&path, backdrop, draws) {
                    say!("shot failed: {e:#}");
                }
                scene.shots.fetch_add(1, Ordering::Relaxed);
                scene.wake_window();
            }
        }
        if painted {
            // SAFETY: a call on the swap chain. The interface is shown as soon as may be.
            if let Some(layers) = &drawer.layers {
                unsafe { layers.ui_swap.Present(0, DXGI_PRESENT(0)) }.ok().context("present the interface")?;
            }
        }
        if draws {
            // For the next refresh of the display (there is room, so this doesn't wait); or,
            // with variable refresh, at once with tearing allowed, so that a monitor that varies
            // its refresh shows the picture now. Only full screen's swap chain may tear (the
            // composition ones aren't, `chain_flags`): measured with `--watch-vblank` on a 240 Hz
            // monitor, 100 pictures a second, its vertical blanks followed them 10.00 ms apart
            // in 8-bit, 10-bit and PQ.
            let vrr = scene.variable_refresh.load(Ordering::Relaxed);
            let gaming = scene.gaming_mode.load(Ordering::Relaxed);
            let tear = drawer.tears && (vrr || gaming);
            if scene.tearing.swap(tear, Ordering::Relaxed) != tear {
                say!(
                    "presenting: {}",
                    if tear {
                        if vrr {
                            "each picture as it arrives, tearing allowed (variable refresh)"
                        } else {
                            "each picture as it arrives, tearing allowed (gaming mode low-latency)"
                        }
                    } else {
                        "at the display's refresh"
                    }
                );
            }
            // SAFETY: a call on the swap chain.
            if let Some(p) = &drawer.presenter {
                let began = Instant::now();
                p.copy(&drawer.swap)?;
                timed(&mut phases[3], began);
            }
            // A flip that may tear comes no sooner after the last than the monitor's fastest
            // refresh on VRR, or it would tear (`monitor::flip_wait`). In fixed-refresh Gaming
            // Mode (`!vrr`), flip immediately without pacing delay.
            let mut due = None::<Instant>;
            if tear && vrr {
                let fastest = scene.vrr_range.lock().unwrap().map_or(0, |r| r.1);
                let wait = match last_flip {
                    Some(at) if !held_last => crate::monitor::flip_wait(at.elapsed(), fastest),
                    _ => Duration::ZERO,
                };
                held_last = !wait.is_zero();
                if held_last {
                    let until = Instant::now() + wait;
                    // The sleep for most of it, the rest watched: a sleep alone comes back late.
                    std::thread::sleep(wait.saturating_sub(Duration::from_micros(700)));
                    while Instant::now() < until {
                        std::hint::spin_loop();
                    }
                    due = Some(until);
                    flips_held += 1;
                }
            }
            let began = Instant::now();
            if tear {
                last_flip = Some(due.unwrap_or(began));
            }
            let presented = unsafe { if tear { drawer.swap.Present(0, DXGI_PRESENT_ALLOW_TEARING) } else { drawer.swap.Present(1, DXGI_PRESENT(0)) } };
            timed(&mut phases[4], began);
            if new && scene.measure.load(Ordering::Relaxed) {
                drawer.cadence.sent(&drawer.swap, picture.as_ref(), drawing_at);
            }
            room = false;
            presented.ok().context("present")?;
            // Sample DXGI frame statistics unconditionally so `Scene::last_sync_qpc` stays fresh
            // for periodic host Vsync-phase locking, sharing the query with `Cadence` when enabled.
            let mut stats = DXGI_FRAME_STATISTICS::default();
            // SAFETY: a plain query on the live swap chain into a stack structure.
            let stats_res = unsafe { drawer.swap.GetFrameStatistics(&mut stats) }.map(|()| stats);
            match &stats_res {
                Ok(s) if s.SyncQPCTime != 0 => scene.last_sync_qpc.store(s.SyncQPCTime, Ordering::Relaxed),
                Err(e) if e.code() == DXGI_ERROR_FRAME_STATISTICS_DISJOINT => scene.last_sync_qpc.store(0, Ordering::Relaxed),
                _ => {}
            }
            // For tests: how the pictures reach the screen, in the log every few seconds.
            if new && scene.measure.load(Ordering::Relaxed) {
                drawer.cadence.note_result(stats_res);
                if let Some(line) = drawer.cadence.report(&drawer.swap, drawer.size, scene.refresh_hz.load(Ordering::Relaxed), tear) {
                    let ms = |us: u64| us as f64 / 1000.0;
                    say!(
                        "presenting: {line}; this thread's time: {:.0} ms waiting for room, {:.0} painting the interface, {:.0} drawing, {:.0} copying to full screen's swap chain, {:.0} presenting; {flips_held} flips held back so as not to tear",
                        ms(phases[0]),
                        ms(phases[1]),
                        ms(phases[2]),
                        ms(phases[3]),
                        ms(phases[4])
                    );
                    phases = [0; 5];
                    flips_held = 0;
                }
            }
            if (presented == DXGI_STATUS_OCCLUDED) != occluded {
                occluded = !occluded;
                say!("the window is {}", if occluded { "covered or has no desktop to be on: presenting isn't paced by a display" } else { "visible again" });
            }
        }
        if let (true, Some(s), Some(picture)) = (new, &session, &picture) {
            first.get_or_insert_with(Instant::now);
            s.presented.fetch_add(1, Ordering::Relaxed);
            s.presented_total.fetch_add(1, Ordering::Relaxed);
            if let Some(age) = picture.age_us {
                s.age_presented_us.store(age as u64 + picture.decoded.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
        drawer.shown = picture;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A normalised place in a plane `texels` wide, in that plane's texels.
    fn texels(at: f32, texels: u32) -> f32 {
        at * texels as f32
    }

    /// How much of the texel past the picture a bilinear sample at `at` (in texels) takes in a
    /// plane whose picture is `visible` texels wide: none, at or before the last centre.
    fn beyond(at: f32, visible: u32) -> f32 {
        (at - (visible as f32 - 0.5)).max(0.0)
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn chroma_of_420_stops_at_its_own_last_texel() {
        // 1600x900 in a surface aligned to 128 (1664x1024): chroma is 832x512, with 800x450 of
        // picture, so the last centres are 799.5 and 449.5. The luma's limit would have been
        // 799.75 and 449.75: a quarter of chroma column 800 and row 450.
        let [lx, ly, cx, cy] = sample_limits((1600, 900), (1664, 1024), (2, 2));
        assert!(near(texels(lx, 1664), 1599.5) && near(texels(ly, 1024), 899.5));
        assert!(near(texels(cx, 832), 799.5) && near(texels(cy, 512), 449.5));
        assert!(near(cx, 1599.0 / 1664.0) && near(cy, 899.0 / 1024.0));
        assert!(near(texels(lx, 832), 799.75), "the old limit, read in chroma texels");
        // 1554x790 (a window's size; 128 divides neither) in 1664x896.
        let [lx, ly, cx, cy] = sample_limits((1554, 790), (1664, 896), (2, 2));
        assert!(near(texels(lx, 1664), 1553.5) && near(texels(ly, 896), 789.5));
        assert!(near(texels(cx, 832), 776.5) && near(texels(cy, 448), 394.5));
        // 1920x1080: whole surfaces across (1920 is 15 x 128), 72 rows of padding down.
        let [_, _, cx, cy] = sample_limits((1920, 1080), (1920, 1152), (2, 2));
        assert!(near(texels(cx, 960), 959.5) && near(texels(cy, 576), 539.5));
    }

    #[test]
    fn sizes_16_and_2_divide_but_128_does_not() {
        // 1552x784: 16 divides both; 1554x786: only 2 does.
        for (w, h) in [(1552u32, 784u32), (1554, 786)] {
            let t = (w.next_multiple_of(128), h.next_multiple_of(128));
            let [_, _, cx, cy] = sample_limits((w, h), t, (2, 2));
            assert!(near(texels(cx, t.0 / 2), w as f32 / 2.0 - 0.5), "{w}x{h}");
            assert!(near(texels(cy, t.1 / 2), h as f32 / 2.0 - 0.5), "{w}x{h}");
        }
    }

    #[test]
    fn an_odd_side_keeps_the_chroma_texel_that_is_half_picture() {
        // 1555 wide: chroma column 777 covers luma 1554 (picture) and 1555 (not), so it is the
        // last one sampled, at its centre.
        let [_, _, cx, cy] = sample_limits((1555, 791), (1664, 896), (2, 2));
        assert!(near(texels(cx, 832), 777.5) && near(texels(cy, 448), 395.5));
    }

    #[test]
    fn a_picture_the_size_of_its_texture_samples_to_the_last_centre() {
        let [lx, ly, cx, cy] = sample_limits((1664, 1024), (1664, 1024), (2, 2));
        assert!(near(texels(lx, 1664), 1663.5) && near(texels(ly, 1024), 1023.5));
        assert!(near(texels(cx, 832), 831.5) && near(texels(cy, 512), 511.5));
        assert!(cx < 1.0 && cy < 1.0);
    }

    #[test]
    fn chroma_of_444_keeps_the_luma_limit() {
        // Y410 or AYUV from the card (padded), or 4:4:4 from the CPU or NVDEC (exact size).
        for (visible, texture) in [((1554, 790), (1664, 896)), ((1554, 790), (1554, 790)), ((1555, 791), (1555, 791))] {
            let [lx, ly, cx, cy] = sample_limits(visible, texture, (1, 1));
            assert_eq!((lx, ly), (cx, cy));
            assert!(near(texels(lx, texture.0), visible.0 as f32 - 0.5));
        }
    }

    #[test]
    fn chroma_from_the_cpu_is_its_own_size() {
        // 4:2:0 from the CPU: the luma texture is the picture's size, the chroma half of it
        // rounded up (777x395 for 1554x790, 778x396 for 1555x791).
        let [_, _, cx, cy] = sample_limits((1554, 790), (1554, 790), (2, 2));
        assert!(near(texels(cx, 777), 776.5) && near(texels(cy, 395), 394.5));
        let [_, _, cx, cy] = sample_limits((1555, 791), (1555, 791), (2, 2));
        assert!(near(texels(cx, 778), 777.5) && near(texels(cy, 396), 395.5));
    }

    #[test]
    fn vsync_phase_projection_handles_past_future_and_stale_qpc() {
        let freq = 10_000_000i64; // 10 MHz standard Windows QPC
        let period = 16_667u32; // 60 Hz
        let host_now = 5_000_000u64;

        // Past SyncQPCTime 5 ms ago -> next vsync is 11.667 ms ahead.
        let now_qpc = 100_000_000i64;
        let sync_5ms_ago = now_qpc - 50_000;
        assert_eq!(compute_next_vsync_host_us(sync_5ms_ago, now_qpc, freq, host_now, period), Some(host_now + 11_667));

        // Past SyncQPCTime 1 full period + 5 ms ago -> identical phase.
        let sync_21ms_ago = now_qpc - 216_670;
        assert_eq!(compute_next_vsync_host_us(sync_21ms_ago, now_qpc, freq, host_now, period), Some(host_now + 11_667));

        // Exact boundary (elapsed % period == 0) -> strictly one full period ahead.
        assert_eq!(compute_next_vsync_host_us(now_qpc, now_qpc, freq, host_now, period), Some(host_now + 16_667));

        // Slightly in the future (e.g. DWM upcoming qpcVBlank 4 ms ahead).
        assert_eq!(compute_next_vsync_host_us(now_qpc + 40_000, now_qpc, freq, host_now, period), Some(host_now + 4_000));

        // Stale (> 2 s) or invalid inputs -> None.
        assert_eq!(compute_next_vsync_host_us(now_qpc - 30_000_000, now_qpc, freq, host_now, period), None);
        assert_eq!(compute_next_vsync_host_us(0, now_qpc, freq, host_now, period), None);
        assert_eq!(compute_next_vsync_host_us(sync_5ms_ago, now_qpc, freq, 0, period), None);
        assert_eq!(compute_next_vsync_host_us(sync_5ms_ago, now_qpc, freq, host_now, 0), None);
    }

    #[test]
    fn nothing_beyond_the_picture_is_ever_blended_in() {
        for v in 2..=2200u32 {
            for align in [1, 2, 16, 64, 128] {
                let t = v.next_multiple_of(align).next_multiple_of(2);
                let [l, _, c, _] = sample_limits((v, v), (t, t), (2, 2));
                assert!(beyond(texels(l, t), v) < 1e-3, "luma, {v} in {t}");
                assert!(beyond(texels(c, t / 2), v.div_ceil(2)) < 1e-3, "chroma, {v} in {t}");
                // And it is the last centre itself, not short of it.
                assert!(near(texels(c, t / 2), v.div_ceil(2) as f32 - 0.5), "chroma, {v} in {t}");
            }
        }
    }
}
