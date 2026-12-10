//! Whether GPUI can open a window here, asked before `run_window`: where it can't, GPUI's window
//! doesn't open, and a host should say why (and the tray go on with its icon) instead. It asks what
//! GPUI will ask, in its order: which display, then a graphics device to draw with, from the same
//! wgpu instance (Vulkan, else OpenGL) GPUI's `WgpuContext` makes.

use gpui_renderer_wgpu::{WgpuContext, wgpu};

use crate::NoWindow;

pub fn check() -> Result<(), NoWindow> {
    display()?;
    gpu()
}

fn display() -> Result<(), NoWindow> {
    match gpui::guess_compositor() {
        "Wayland" => {
            if crate::desktop::wayland_globals().is_none() {
                let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
                return Err(NoWindow::NoCompositor(format!(
                    "the Wayland display \"{display}\" doesn't answer"
                )));
            }
        }
        "X11" => {}
        _ => return Err(NoWindow::NoDisplay),
    }
    Ok(())
}

/// Any device GPUI's instance offers. GPUI then picks among them (the discrete card first, or the
/// one `GPUI_DEVICE_ID` names) with the window's surface, which isn't there yet.
fn gpu() -> Result<(), NoWindow> {
    let backends = wgpu::Backends::VULKAN | wgpu::Backends::GL;
    let instance = WgpuContext::instance(None);
    let adapters = futures::executor::block_on(instance.enumerate_adapters(backends));
    if adapters.is_empty() {
        return Err(NoWindow::NoGpu("neither Vulkan nor OpenGL offers one".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHILD: &str = "GUESTHOUSE_UI_CHECK_CHILD";

    /// With no Vulkan driver and no EGL vendor to load (the variables naming none), the check is an
    /// `Err`. Run in a child of this test binary, as the variables have to be there before the
    /// loaders start.
    #[test]
    fn no_driver_is_an_error() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "window_check::tests::child_gpu", "--nocapture"])
            .env(CHILD, "1")
            .env("VK_DRIVER_FILES", "/nonexistent/icd.json")
            .env("VK_ICD_FILENAMES", "/nonexistent/icd.json")
            .env("__EGL_VENDOR_LIBRARY_FILENAMES", "/nonexistent/egl.json")
            .env("__EGL_VENDOR_LIBRARY_DIRS", "/nonexistent")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
    }

    #[test]
    fn child_gpu() {
        if std::env::var_os(CHILD).is_none() {
            return;
        }
        let err = gpu().expect_err("a device with no driver");
        assert!(err.to_string().contains("Vulkan"), "{err}");
    }
}
