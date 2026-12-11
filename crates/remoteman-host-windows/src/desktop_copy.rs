//! Recovery for an Only session where Windows has composed the virtual desktop but IddCx
//! has no swap chain to hand the driver. GDI reads the confirmed display into an SDR bitmap.
use std::ffi::c_void;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11ShaderResourceView, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::*;
use windows::core::{HSTRING, PCWSTR};

use crate::capture::{Gpu, Take};
use crate::display::Area;
use crate::{ccd, desk, vdd::Metadata};

pub const MAX_FPS: u32 = 30;

fn only_area(paths: &[ccd::Shown], device: &str, monitor: u32) -> Option<Area> {
    let [path] = paths else { return None };
    (path.device.eq_ignore_ascii_case(device) && ccd::matches(&path.monitor, &ccd::driver_monitor(monitor))).then_some(Area {
        left: path.left, top: path.top, width: path.width, height: path.height,
    })
}

pub fn adapters() -> Result<Vec<(u32, i32)>> {
    let mut list = Vec::new();
    // GDI pixels live in system memory, so any hardware adapter with a working encoder can upload them.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(i) else { break };
            let desc = adapter.GetDesc1()?;
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
                list.push((desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart));
            }
        }
    }
    Ok(list)
}

struct Dc(HDC);
impl Drop for Dc {
    fn drop(&mut self) {
        unsafe { let _ = DeleteDC(self.0); }
    }
}

struct Bitmap {
    memory: Dc,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut c_void,
    length: usize,
}

impl Bitmap {
    fn new(width: u32, height: u32) -> Result<Self> {
        ensure!((64..=8192).contains(&width) && (64..=8192).contains(&height), "unsupported desktop copy size {width}x{height}");
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: width as i32, biHeight: -(height as i32), biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0,
            ..Default::default()
        };
        // Top-down 32-bit DIB rows are naturally DWORD-aligned, with no row padding.
        unsafe {
            let memory = Dc(CreateCompatibleDC(None));
            ensure!(!memory.0.is_invalid(), "could not create the GDI memory DC");
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(memory.0), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old = SelectObject(memory.0, bitmap.into());
            if old.is_invalid() || bits.is_null() {
                if !old.is_invalid() { let _ = SelectObject(memory.0, old); }
                let _ = DeleteObject(bitmap.into());
                anyhow::bail!("could not select the desktop bitmap");
            }
            Ok(Self { memory, bitmap, old, bits, length: width as usize * height as usize * 4 })
        }
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.memory.0, self.old);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

pub struct DesktopCopy {
    device: String,
    monitor: u32,
    pub meta: Metadata,
    bitmap: Bitmap,
    previous: Vec<u8>,
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    next_sample: Instant,
    interval: Duration,
}

impl DesktopCopy {
    pub fn open(gpu: &Gpu, device: &str, monitor: u32, fps: u32) -> Result<Self> {
        let area = only_area(ccd::sole_display()?.as_slice(), device, monitor).context("Windows has not confirmed the sole active virtual display")?;
        let (width, height) = (area.width, area.height);
        let bitmap = Bitmap::new(width, height)?;
        let mut previous = Vec::new();
        previous.try_reserve_exact(bitmap.length)?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width, Height: height, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        // Metadata consists of numbers. The copied SDR desktop has no driver timing or HDR metadata.
        let mut meta: Metadata = unsafe { std::mem::zeroed() };
        (meta.width, meta.height, meta.format) = (width, height, desc.Format.0 as u32);
        (meta.luid_low, meta.luid_high) = gpu.luid;
        let mut texture = None;
        let mut view = None;
        unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let texture = texture.context("no desktop upload texture")?;
        unsafe { gpu.device.CreateShaderResourceView(&texture, None, Some(&mut view))? };
        let interval = Duration::from_secs_f64(1.0 / fps.clamp(1, MAX_FPS) as f64);
        Ok(Self { device: device.into(), monitor, meta, bitmap, previous, texture, view: view.context("no desktop upload view")?, next_sample: Instant::now(), interval })
    }

    pub fn take<R>(&mut self, gpu: &Gpu, again: bool, read: impl FnOnce(&ID3D11ShaderResourceView, &Metadata) -> R) -> Result<Take<R>> {
        let delay = self.next_sample.saturating_duration_since(Instant::now());
        if !delay.is_zero() {
            std::thread::sleep(delay.min(Duration::from_millis(8)));
            return Ok(Take::Nothing);
        }
        self.next_sample = Instant::now() + self.interval;
        let Some(desktop) = desk::follow() else { return Ok(Take::Nothing) };
        let target = || only_area(ccd::sole_display().ok()?.as_slice(), &self.device, self.monitor);
        let Some(area) = target() else { return Ok(Take::Nothing) };
        if (area.width, area.height) != (self.meta.width, self.meta.height) {
            return Ok(Take::Stale);
        }
        // A DC for the named monitor has its own (0,0) origin. Never substitute the primary DC.
        let name = HSTRING::from(self.device.as_str());
        let source = Dc(unsafe { CreateDCW(&name, PCWSTR::null(), PCWSTR::null(), None) });
        if source.0.is_invalid() { return Ok(Take::Nothing); }
        unsafe {
            if BitBlt(self.bitmap.memory.0, 0, 0, area.width as i32, area.height as i32, Some(source.0), 0, 0, SRCCOPY | CAPTUREBLT).is_err() || !GdiFlush().as_bool() {
                return Ok(Take::Nothing);
            }
        }
        drop(source);
        if target() != Some(area) || desk::follow().as_deref() != Some(desktop.as_str()) { return Ok(Take::Nothing); }
        // GdiFlush completed all writes and the selected DIB stays alive throughout the upload.
        let pixels = unsafe { std::slice::from_raw_parts(self.bitmap.bits.cast::<u8>(), self.bitmap.length) };
        if self.previous != pixels {
            unsafe { gpu.context.UpdateSubresource(&self.texture, 0, None, self.bitmap.bits, area.width * 4, 0) };
            self.previous.clear();
            self.previous.extend_from_slice(pixels);
            self.meta.frame_counter += 1;
        } else if !again {
            return Ok(Take::Nothing);
        }
        Ok(Take::Frame(read(&self.view, &self.meta)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_copy_requires_the_single_assigned_virtual_target() {
        let output = r"\\.\DISPLAY2";
        let target = ccd::Shown { device: output.into(), monitor: r"\\?\display#rmn0001#5&123&0&uid256#{guid}".into(), left: 0, top: 0, width: 1920, height: 1080, refresh: 60 };
        let paths = std::slice::from_ref(&target);
        assert!(only_area(paths, output, 0).is_some());
        assert!(only_area(paths, output, 1).is_none());
        assert!(only_area(paths, r"\\.\DISPLAY1", 0).is_none());
        assert!(only_area(&[], output, 0).is_none());
        assert!(only_area(&[target.clone(), target], output, 0).is_none());
    }
    /// Run in an interactive Windows session with one active Remoteman virtual display.
    #[test]
    #[ignore = "requires an active Only display and a hardware HEVC encoder"]
    fn only_desktop_delivers_changed_pixels_to_the_hardware_encoder() -> Result<()> {
        use crate::{convert, encode};
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;

        struct Mark(HWND);
        impl Drop for Mark {
            fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.0); } }
        }

        use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2); }
        desk::follow().context("could not select the input desktop")?;
        let target = ccd::sole_display()?.context("expected a single active display")?;
        let monitor = (0..32).find(|&n| ccd::matches(&target.monitor, &ccd::driver_monitor(n))).context("expected a Remoteman monitor")?;
        let gpu = adapters()?.into_iter().filter_map(|l| Gpu::on_adapter(l).ok()).find(|g| g.vendor == 0x10de).context("expected NVIDIA")?;
        let mut desktop = DesktopCopy::open(&gpu, &target.device, monitor, MAX_FPS)?;
        let (width, height) = (desktop.meta.width, desktop.meta.height);
        let mode = encode::MODES[1];
        let input = convert::input_for(desktop.meta.format, false, 80.0)?.0;
        let converter = convert::Converter::new(&gpu, width, height, input, convert::Output::Sdr, true)?;
        let mut encoder = encode::open(&gpu, &converter.output, &encode::Settings { mode, width, height, fps: MAX_FPS, bitrate: 40_000_000, hdr: false, light: None })?;
        // Each popup covers the same small region. Its center must change in the actual DIB.
        for (number, expected) in [255u8, 0, 255].into_iter().enumerate() {
            let mark = Mark(unsafe { CreateWindowExW(WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("STATIC"), w!(""),
                WS_POPUP, target.left + 20, target.top + 20, 64, 64, None, None, None, None)? });
            unsafe {
                let _ = ShowWindow(mark.0, SW_SHOWNOACTIVATE);
                let _ = UpdateWindow(mark.0);
                let dc = GetDC(Some(mark.0));
                ensure!(!dc.is_invalid(), "could not paint marker");
                let color = if expected == 0 { BLACK_BRUSH } else { WHITE_BRUSH };
                let rect = windows::Win32::Foundation::RECT { left: 0, top: 0, right: 64, bottom: 64 };
                let painted = FillRect(dc, &rect, HBRUSH(GetStockObject(color).0));
                let _ = GdiFlush();
                let _ = ReleaseDC(Some(mark.0), dc);
                ensure!(painted != 0, "could not fill marker");
            }
            let start = Instant::now();
            loop {
                let i = (40 * width as usize + 40) * 4;
                ensure!(start.elapsed() < Duration::from_secs(3), "marker {number} on {}: expected {expected}, read {:?} in {} frames", target.device, desktop.previous.get(i..i+3), desktop.meta.frame_counter);
                if let Take::Frame(()) = desktop.take(&gpu, true, |view, _| converter.convert(&gpu, view))? {
                    if desktop.previous[i..i+3] == [expected; 3] { break; }
                }
            }
            let made = encoder.encode_how(0, number as u64, remoteman_encode::How { idr: true, first: number == 0, ..Default::default() })?;
            ensure!(made.key && !made.data.is_empty(), "expected an encoded HEVC keyframe");
            println!("Marker {number}: RGB {expected}, {} encoded bytes on {} at {width}x{height}", made.data.len(), gpu.adapter);
        }
        Ok(())
    }

}
