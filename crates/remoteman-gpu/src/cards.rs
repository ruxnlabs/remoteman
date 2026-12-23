//! The computer's graphics cards, and which of them are discrete, whoever made them.
//!
//! A card is discrete when its Vulkan driver says so (NVIDIA, an AMD Radeon card, an Intel
//! Arc card); an AMD or Intel processor's own graphics says "integrated". Without Vulkan for
//! a card, it counts as discrete when the firmware didn't start on it (`boot_vga`), the same
//! guess Mesa and switcheroo-control make.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use ash::vk;

pub const NVIDIA: u32 = 0x10de;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// Its render node, e.g. `/dev/dri/renderD128`.
    pub node: PathBuf,
    /// Its PCI vendor (0x10de NVIDIA, 0x1002 AMD, 0x8086 Intel), if it has one.
    pub vendor: Option<u32>,
    /// Its device's name in sysfs, e.g. `0000:01:00.0` for a PCI card.
    pub bus: String,
    /// Human-readable device name (from Vulkan when available, else vendor fallback).
    pub name: String,
    pub discrete: bool,
}

/// Every card with a render node, one per device, in render node order.
pub fn cards() -> Vec<Card> {
    list(vulkan_info())
}

/// The same without asking Vulkan, which loads every card's driver and can wake a discrete
/// card that sleeps: `discrete` is only the firmware guess.
pub fn cards_quietly() -> Vec<Card> {
    list(Vec::new())
}

fn fallback_name(vendor: Option<u32>) -> String {
    match vendor {
        Some(NVIDIA) => "NVIDIA GPU".into(),
        Some(0x1002) => "AMD GPU".into(),
        Some(0x8086) => "Intel GPU".into(),
        _ => "GPU".into(),
    }
}

fn list(info: Vec<((i64, i64), vk::PhysicalDeviceType, String)>) -> Vec<Card> {
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD"))).collect();
    nodes.sort();
    let mut all: Vec<Card> = Vec::new();
    for sys in nodes {
        let Some(name) = sys.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let device = sys.join("device");
        let Some(bus) = std::fs::canonicalize(&device).ok().and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned())) else { continue };
        if all.iter().any(|c| c.bus == bus) {
            continue;
        }
        let node = Path::new("/dev/dri").join(&name);
        let vendor = hex(&device.join("vendor"));
        let rdev = std::fs::metadata(&node).map(|m| m.rdev()).ok();
        let said = rdev.and_then(|r| info.iter().find(|t| t.0 == (libc::major(r) as i64, libc::minor(r) as i64)));
        let discrete = match said {
            Some((_, kind, _)) => *kind == vk::PhysicalDeviceType::DISCRETE_GPU,
            None => std::fs::read_to_string(device.join("boot_vga")).map_or(true, |s| s.trim() != "1"),
        };
        let label = said
            .map(|(_, _, dev_name)| dev_name.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| fallback_name(vendor));
        all.push(Card { node, vendor, bus, name: label, discrete });
    }
    all
}

/// Find a card matching a user selector: PCI bus ID (case-insensitive, e.g. `0000:01:00.0`),
/// full render node path (e.g. `/dev/dri/renderD128`), or render node basename (`renderD128`).
pub fn card_by_selector<'a>(selector: &str, all: &'a [Card]) -> Option<&'a Card> {
    let sel = selector.trim();
    if sel.is_empty() {
        return None;
    }
    all.iter().find(|c| {
        c.bus.eq_ignore_ascii_case(sel)
            || c.node.to_string_lossy() == sel
            || c.node.file_name().is_some_and(|n| n.to_string_lossy() == sel)
    })
}

/// The card a DRM device number (a render or primary node) belongs to.
pub fn card_of(major: u64, minor: u64, all: &[Card]) -> Option<Card> {
    let device = std::fs::canonicalize(format!("/sys/dev/char/{major}:{minor}/device")).ok()?;
    let bus = device.file_name()?.to_string_lossy().into_owned();
    all.iter().find(|c| c.bus == bus).cloned()
}

/// The card to use instead of `main` (the one the desktop is drawn on) when the discrete one
/// is wanted: none where `main` is discrete already, or there is no other discrete card. With
/// several, an NVIDIA one first (laptops carry at most one dGPU; a desktop with two keeps its
/// own, being drawn on a discrete card).
pub fn discrete_instead_of(main: &Card, all: &[Card]) -> Option<Card> {
    if main.discrete {
        return None;
    }
    let others: Vec<&Card> = all.iter().filter(|c| c.bus != main.bus && c.discrete).collect();
    others.iter().find(|c| c.vendor == Some(NVIDIA)).or(others.first()).map(|c| (*c).clone())
}

fn hex(path: &Path) -> Option<u32> {
    let v = std::fs::read_to_string(path).ok()?;
    u32::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok()
}

/// Each Vulkan device's render node number, type, and device name.
fn vulkan_info() -> Vec<((i64, i64), vk::PhysicalDeviceType, String)> {
    let Ok((_, instance)) = crate::vulkan() else { return Vec::new() };
    // SAFETY: plain queries on the program's instance.
    unsafe {
        let Ok(devices) = instance.enumerate_physical_devices() else { return Vec::new() };
        devices
            .into_iter()
            .filter_map(|p| {
                let exts = instance.enumerate_device_extension_properties(p).ok()?;
                if !exts.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::ext::physical_device_drm::NAME)) {
                    return None;
                }
                let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
                let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
                instance.get_physical_device_properties2(p, &mut props);
                // Copied out first: `props` holds `drm` borrowed until its last use.
                let kind = props.properties.device_type;
                let dev_name = std::ffi::CStr::from_ptr(props.properties.device_name.as_ptr()).to_string_lossy().trim().to_owned();
                (drm.has_render == vk::TRUE).then_some(((drm.render_major, drm.render_minor), kind, dev_name))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(n: u32, vendor: u32, bus: &str, discrete: bool) -> Card {
        Card { node: PathBuf::from(format!("/dev/dri/renderD{n}")), vendor: Some(vendor), bus: bus.into(), name: fallback_name(Some(vendor)), discrete }
    }

    #[test]
    fn which_instead() {
        let amd_apu = card(128, 0x1002, "0000:0e:00.0", false);
        let nvidia = card(129, NVIDIA, "0000:01:00.0", true);
        let intel = card(128, 0x8086, "0000:00:02.0", false);
        let arc = card(129, 0x8086, "0000:03:00.0", true);
        let radeon = card(129, 0x1002, "0000:03:00.0", true);
        // Laptops: the desktop on the integrated card.
        assert_eq!(discrete_instead_of(&amd_apu, &[amd_apu.clone(), nvidia.clone()]), Some(nvidia.clone()));
        assert_eq!(discrete_instead_of(&intel, &[intel.clone(), arc.clone()]), Some(arc.clone()));
        assert_eq!(discrete_instead_of(&intel, &[intel.clone(), radeon.clone()]), Some(radeon.clone()));
        // A desktop drawn on its discrete card, with the processor's graphics beside it.
        assert_eq!(discrete_instead_of(&nvidia, &[amd_apu.clone(), nvidia.clone()]), None);
        // Only one card.
        assert_eq!(discrete_instead_of(&intel, std::slice::from_ref(&intel)), None);
    }

    #[test]
    fn selector_matches_bus_path_and_basename() {
        let c1 = card(128, NVIDIA, "0000:01:00.0", true);
        let c2 = card(129, NVIDIA, "0000:0b:00.0", true);
        let all = [c1.clone(), c2.clone()];
        assert_eq!(card_by_selector("0000:01:00.0", &all), Some(&c1));
        assert_eq!(card_by_selector("0000:0B:00.0", &all), Some(&c2));
        assert_eq!(card_by_selector(" /dev/dri/renderD129 ", &all), Some(&c2));
        assert_eq!(card_by_selector("renderD128", &all), Some(&c1));
        assert_eq!(card_by_selector("0000:99:00.0", &all), None);
        assert_eq!(card_by_selector("", &all), None);
    }
}
