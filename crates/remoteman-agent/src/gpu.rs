//! Which GPU encodes, and the two halves of the picture path for it: NVENC (fed by the Vulkan
//! converter) on NVIDIA, VA-API on AMD and Intel.
//!
//! The compositor's GPU is found as Mutter finds its primary GPU: a render node tagged
//! `mutter-device-preferred-primary` in udev, else the one the firmware booted with
//! (boot_vga), else the first. Where that is a discrete card, or the only card, it encodes,
//! as before. Where it is the processor's own graphics and the computer has a discrete card
//! too (a laptop), the discrete card encodes, whoever made it, unless the owner chose the
//! integrated one (`graphics=integrated` in the host's settings, from its window, or
//! `REMOTEMAN_GPU=integrated`). The compositor is then asked for linear buffers, the one
//! layout both cards read, and the discrete card reads them across: tried once with a small
//! picture before choosing that way, and if it can't, the compositor's card encodes after all.
//! `REMOTEMAN_ENCODER=nvenc`, `vaapi` or `vaapi:/dev/dri/renderDN` overrides all of it;
//! `REMOTEMAN_DESKTOP_GPU=/dev/dri/renderDN` names the compositor's card, for tests.

use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use remoteman_core::{self as control, Mode};
use remoteman_encode::vaapi::{self, Caps};
use remoteman_encode::{Codec, Config, Encoder, How, Made, WanEncodeTuning};
use remoteman_gpu::cards::{self, Card};
use remoteman_gpu::{Chroma, Converter};

#[derive(Debug)]
pub enum Backend {
    /// `across`: the compositor is on another card, and its buffers are linear.
    Nvenc { node: Option<PathBuf>, bus: Option<String>, name: String, across: bool },
    Vaapi { node: PathBuf, caps: Caps, name: String, across: bool },
}

impl Backend {
    fn across(&self) -> bool {
        match self {
            Backend::Nvenc { across, .. } | Backend::Vaapi { across, .. } => *across,
        }
    }
}

static CHOICE: Mutex<String> = Mutex::new(String::new());

/// The owner's choice, from the saved settings (`auto`, `discrete`, `integrated`, a PCI bus ID,
/// or a DRM render node). Must be set before the first session (the encoder is chosen then, once).
pub fn set_choice(choice: &str) {
    let trimmed = choice.trim();
    *CHOICE.lock().unwrap() = if trimmed.is_empty() { "auto".into() } else { trimmed.to_owned() };
}

fn chosen_setting() -> String {
    if let Ok(env) = std::env::var("REMOTEMAN_GPU") {
        let trimmed = env.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let stored = CHOICE.lock().unwrap().clone();
    if stored.is_empty() { "auto".into() } else { stored }
}

/// Whether this computer has more than one graphics card (for the window to offer a choice).
pub fn two_cards() -> bool {
    std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("renderD")).count() > 1
}

/// The graphics cards present on this machine, cached so 1 Hz status polling never wakes a
/// sleeping discrete GPU repeatedly. On single-GPU machines this skips Vulkan enumeration.
pub fn available_cards() -> Vec<Card> {
    static CARDS: OnceLock<Vec<Card>> = OnceLock::new();
    CARDS
        .get_or_init(|| {
            if two_cards() {
                cards::cards()
            } else {
                cards::cards_quietly()
            }
        })
        .clone()
}

/// The encoder chosen, in words, for the window; empty before the first session.
pub fn encoding_on() -> String {
    static CHOSEN_WORDS: OnceLock<String> = OnceLock::new();
    match CHOSEN.get() {
        Some(b) => CHOSEN_WORDS
            .get_or_init(|| match b {
                Backend::Nvenc { name, across, .. } => {
                    let base = if name.is_empty() { "NVENC".to_owned() } else { format!("NVENC on {name}") };
                    format!("{base}{}", if *across { " (cross-GPU)" } else { "" })
                }
                Backend::Vaapi { node, caps, name, across } => {
                    let label = if name.is_empty() { node.display().to_string() } else { name.clone() };
                    format!("VA-API on {label} ({}){}", caps.vendor, if *across { " (cross-GPU)" } else { "" })
                }
            })
            .clone(),
        None => String::new(),
    }
}

static CHOSEN: OnceLock<Backend> = OnceLock::new();

/// The encoder this host uses, chosen once.
pub fn backend() -> &'static Backend {
    CHOSEN.get_or_init(|| {
        let chosen = choose();
        tracing::info!(?chosen, "the encoder");
        chosen
    })
}

fn vaapi_on(node: PathBuf, name: String, across: bool) -> Option<Backend> {
    match vaapi::probe(&node) {
        Some(caps) if caps.convert && (caps.hevc8 || caps.hevc10 || caps.av1_8 || caps.av1_10) => Some(Backend::Vaapi { node, caps, name, across }),
        Some(caps) => {
            tracing::warn!(node = %node.display(), ?caps, "this GPU encodes nothing remoteman sends through VA-API");
            None
        }
        None => None,
    }
}

fn open_card(target: &Card, main: Option<&Card>) -> Option<Backend> {
    let across = main.is_some_and(|m| m.bus != target.bus);
    if target.vendor == Some(cards::NVIDIA) {
        if across {
            let main = main?;
            if let Err(e) = try_nvenc_across(main, target) {
                tracing::warn!(
                    desktop = %main.node.display(),
                    target = %target.node.display(),
                    "selected NVIDIA GPU can't take the desktop GPU's pictures ({e:#})"
                );
                return None;
            }
        }
        return Some(Backend::Nvenc {
            node: Some(target.node.clone()),
            bus: Some(target.bus.clone()),
            name: target.name.clone(),
            across,
        });
    }
    let backend = vaapi_on(target.node.clone(), target.name.clone(), across)?;
    if across {
        let main = main?;
        if let Err(e) = try_vaapi_across(main, target) {
            tracing::warn!(
                desktop = %main.node.display(),
                target = %target.node.display(),
                "selected VA-API GPU can't take the desktop GPU's pictures ({e:#})"
            );
            return None;
        }
    }
    Some(backend)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TargetPlan {
    Explicit(String),
    Integrated,
    Auto,
}

fn plan_choice(choice: &str, all: &[Card]) -> TargetPlan {
    let trimmed = choice.trim();
    if let Some(card) = cards::card_by_selector(trimmed, all) {
        return TargetPlan::Explicit(card.bus.clone());
    }
    if trimmed.eq_ignore_ascii_case("integrated") {
        TargetPlan::Integrated
    } else {
        TargetPlan::Auto
    }
}

fn choose() -> Backend {
    match std::env::var("REMOTEMAN_ENCODER").ok().as_deref() {
        Some("nvenc") => return Backend::Nvenc { node: None, bus: None, name: "NVIDIA".into(), across: false },
        Some(v) if v.starts_with("vaapi") => {
            let all = cards::cards();
            let nodes = match v.strip_prefix("vaapi:") {
                Some(node) => vec![PathBuf::from(node)],
                None => vaapi::render_nodes().into_iter().filter(|n| vendor(n) != Some(0x10de)).collect(),
            };
            if let Some(b) = nodes.into_iter().find_map(|n| {
                let name = all.iter().find(|c| c.node == n).map(|c| c.name.clone()).unwrap_or_default();
                vaapi_on(n, name, false)
            }) {
                return b;
            }
            tracing::warn!("REMOTEMAN_ENCODER={v}, but no GPU here encodes through VA-API");
        }
        Some(v) => tracing::warn!("REMOTEMAN_ENCODER={v} is not nvenc, vaapi or vaapi:NODE; ignored"),
        None => {}
    }
    let Some(primary_node) = primary() else {
        return Backend::Nvenc { node: None, bus: None, name: "NVIDIA".into(), across: false };
    };
    let all = cards::cards();
    let main = all.iter().find(|c| c.node == primary_node);
    let choice = chosen_setting();
    match plan_choice(&choice, &all) {
        TargetPlan::Explicit(bus) => {
            if let Some(target) = all.iter().find(|c| c.bus == bus) {
                tracing::info!(
                    choice = %choice,
                    target = %target.node.display(),
                    bus = %target.bus,
                    "trying explicitly selected GPU"
                );
                if let Some(b) = open_card(target, main) {
                    return b;
                }
                tracing::warn!(target = %target.node.display(), "selected GPU could not be used; falling back to the desktop GPU");
            }
        }
        TargetPlan::Integrated => {
            if let Some(main) = main
                && main.discrete
                && let Some(igpu) = all.iter().find(|c| !c.discrete)
            {
                tracing::info!(desktop = %main.node.display(), integrated = %igpu.node.display(), "the desktop is on a discrete card; trying the integrated one");
                if let Some(b) = open_card(igpu, Some(main)) {
                    return b;
                }
                tracing::warn!("the integrated card can't take the discrete card's pictures; encoding on the desktop GPU");
            }
        }
        TargetPlan::Auto => {
            if let Some(main) = main
                && let Some(other) = cards::discrete_instead_of(main, &all)
            {
                tracing::info!(desktop = %main.node.display(), discrete = %other.node.display(), "the desktop is on the integrated card; trying the discrete one");
                if let Some(b) = open_card(&other, Some(main)) {
                    return b;
                }
                tracing::warn!("the discrete card can't take the integrated card's pictures; encoding on the integrated card");
            }
        }
    }
    if let Some(main) = main
        && let Some(b) = open_card(main, Some(main))
    {
        return b;
    }
    if vendor(&primary_node) == Some(0x10de) {
        return Backend::Nvenc { node: Some(primary_node), bus: None, name: "NVIDIA".into(), across: false };
    }
    vaapi_on(primary_node, String::new(), false).unwrap_or(Backend::Nvenc { node: None, bus: None, name: "NVIDIA".into(), across: false })
}

const TRY: (u32, u32) = (256, 256);

/// Make a linear picture on the compositor's card and have the target NVIDIA converter read it.
fn try_nvenc_across(main: &Card, target: &Card) -> Result<()> {
    let pic = remoteman_gpu::cross::linear_on(&main.node, TRY.0, TRY.1)?;
    let mut conv = Converter::new_on_device_with_depth(Some(&target.node), TRY.0, TRY.1, Chroma::C420, 10, 1).context("Vulkan converter")?;
    let out = conv.convert(std::os::fd::AsRawFd::as_raw_fd(&pic.fd), remoteman_gpu::cross::LINEAR, pic.offset, pic.stride, 0);
    for s in &mut conv.slots {
        if s.fd >= 0 {
            // SAFETY: the converter's own export, taken by nobody.
            drop(unsafe { OwnedFd::from_raw_fd(std::mem::replace(&mut s.fd, -1)) });
        }
    }
    out
}

/// The same for VA-API on another card.
fn try_vaapi_across(main: &Card, other: &Card) -> Result<()> {
    let pic = remoteman_gpu::cross::linear_on(&main.node, TRY.0, TRY.1)?;
    let caps = vaapi::probe(&other.node).context("VA-API")?;
    let (codec, depth) = if caps.hevc10 { (Codec::Hevc, 10) } else if caps.hevc8 { (Codec::Hevc, 8) } else if caps.av1_10 { (Codec::Av1, 10) } else { (Codec::Av1, 8) };
    let (mut conv, _enc) = vaapi::open(&other.node, &vaapi::Config { codec, depth, width: TRY.0, height: TRY.1, fps: 60, bitrate: 1_000_000, slots: 1 })?;
    conv.convert(std::os::fd::AsRawFd::as_raw_fd(&pic.fd), remoteman_gpu::cross::LINEAR, pic.offset, pic.stride, 0)
}

/// The sysfs directory of a render node's device.
fn device(node: &Path) -> PathBuf {
    Path::new("/sys/class/drm").join(node.file_name().unwrap_or_default()).join("device")
}

fn vendor(node: &Path) -> Option<u32> {
    let v = std::fs::read_to_string(device(node).join("vendor")).ok()?;
    u32::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok()
}

/// Whether udev tagged this node, or the card beside it, for Mutter to prefer.
fn preferred(node: &Path) -> bool {
    let mut ids = Vec::new();
    let mut add = |dev: PathBuf| {
        if let Ok(s) = std::fs::read_to_string(dev.join("dev")) {
            ids.push(format!("c{}", s.trim()));
        }
    };
    add(Path::new("/sys/class/drm").join(node.file_name().unwrap_or_default()));
    for card in std::fs::read_dir(device(node).join("drm")).into_iter().flatten().flatten() {
        if card.file_name().to_string_lossy().starts_with("card") {
            add(card.path());
        }
    }
    ids.iter().any(|id| std::fs::read_to_string(Path::new("/run/udev/data").join(id)).is_ok_and(|d| d.lines().any(|l| (l.starts_with("G:") || l.starts_with("Q:")) && l[2..] == *"mutter-device-preferred-primary")))
}

/// The GPU Mutter renders on, by Mutter's own rule.
fn primary() -> Option<PathBuf> {
    // For tests: a desktop started on another card than the rule picks (a headless one).
    if let Some(node) = std::env::var_os("REMOTEMAN_DESKTOP_GPU") {
        return Some(PathBuf::from(node));
    }
    let nodes = vaapi::render_nodes();
    let boot_vga = |n: &PathBuf| std::fs::read_to_string(device(n).join("boot_vga")).is_ok_and(|s| s.trim() == "1");
    nodes.iter().find(|n| preferred(n)).or_else(|| nodes.iter().find(|n| boot_vga(n))).or(nodes.first()).cloned()
}

/// The modes `backend` can send, best first (10-bit followed by 8-bit 4:2:0 SDR).
///
/// Clients that prefer 8-bit SDR (such as Gaming Mode) place 8-bit modes ahead of 10-bit in
/// their offer list, and `session::common` honors the client's preference order. 8-bit is
/// advertised for 4:2:0 SDR only (never 4:4:4).
pub(crate) fn modes_for_backend(backend: &Backend) -> Vec<Mode> {
    let m = |codec, chroma, depth| Mode { codec, chroma, depth };
    use control::{Chroma::*, Codec::*};
    match backend {
        // NVENC checks exact codec support when the session opens (pre-Ada GPUs refuse AV1
        // and `session::first_opened` falls through to the next client-preferred mode).
        Backend::Nvenc { .. } => vec![
            m(Av1, C420, 10),
            m(Hevc, C444, 10),
            m(Hevc, C420, 10),
            m(Av1, C420, 8),
            m(Hevc, C420, 8),
        ],
        Backend::Vaapi { caps, .. } => [m(Av1, C420, 10), m(Hevc, C420, 10), m(Av1, C420, 8), m(Hevc, C420, 8)]
            .into_iter()
            .filter(|m| caps.encodes(if m.codec == Av1 { Codec::Av1 } else { Codec::Hevc }, m.depth))
            .collect(),
    }
}

/// The modes this host's encoder can send, best first.
pub fn modes() -> Vec<Mode> {
    modes_for_backend(backend())
}

/// Validate that a negotiated `mode` is supported by the NVENC + Vulkan-converter path.
/// 8-bit `NV12` is permitted for 4:2:0 SDR only (never 4:4:4); AV1 4:4:4 is unsupported.
pub(crate) fn validate_nvenc_mode(mode: Mode) -> Result<()> {
    anyhow::ensure!(
        mode.depth == 10 || (mode.depth == 8 && mode.chroma == control::Chroma::C420),
        "NVENC supports 10-bit (4:2:0/4:4:4) and 8-bit SDR 4:2:0 only, got {mode:?}"
    );
    anyhow::ensure!(
        !(mode.codec == control::Codec::Av1 && mode.chroma == control::Chroma::C444),
        "NVENC does not support AV1 4:4:4, got {mode:?}"
    );
    Ok(())
}

/// The capture thread's half: the compositor's buffer into the encoder's picture.
pub enum Conv {
    Nv(Converter),
    Va(vaapi::Converter),
}

impl Conv {
    pub fn size(&self) -> (u32, u32) {
        match self {
            Conv::Nv(c) => (c.width, c.height),
            Conv::Va(c) => (c.width, c.height),
        }
    }

    pub fn reset_images(&mut self) {
        match self {
            Conv::Nv(c) => c.reset_images(),
            Conv::Va(c) => c.reset_images(),
        }
    }

    pub fn convert(&mut self, fd: i32, modifier: u64, offset: u32, stride: u32, slot: usize) -> Result<()> {
        match self {
            Conv::Nv(c) => c.convert(fd, modifier, offset, stride, slot),
            Conv::Va(c) => c.convert(fd, modifier, offset, stride, slot),
        }
    }
}

/// What the encoder thread opens its encoder from.
pub enum Opener {
    Nv { inputs: Vec<(OwnedFd, u64)>, pitch: u32, depth: u8, bus: Option<String> },
    Va(vaapi::Encoder),
}

impl Opener {
    pub fn open_tuned(self, cfg: &Config, tuning: &WanEncodeTuning) -> Result<Enc> {
        match self {
            Opener::Nv { inputs, pitch, depth, bus } => {
                // Keep NVENC's registered surface format (`NV12` vs `P010`/4:4:4) locked to the
                // converter slot depth; `OwnedFd` closes any unused fds on early error.
                let tuning = (*tuning).with_depth(depth);
                let mut enc = Encoder::new_tuned_on(bus.as_deref(), cfg, &tuning)?;
                for (fd, size) in inputs {
                    enc.add_input(fd.into_raw_fd(), size, pitch)?;
                }
                Ok(Enc::Nv(enc))
            }
            Opener::Va(e) => Ok(Enc::Va(e)),
        }
    }
}

/// The encoder thread's half.
pub enum Enc {
    Nv(Encoder),
    Va(vaapi::Encoder),
}

impl Enc {
    pub fn note(&self) -> &str {
        match self {
            Enc::Nv(e) => &e.note,
            Enc::Va(e) => &e.note,
        }
    }

    /// Recent frames a loss can be answered from (none with VA-API: every loss is a keyframe).
    pub fn short_term(&self) -> u32 {
        match self {
            Enc::Nv(e) => e.short_term(),
            Enc::Va(_) => 0,
        }
    }

    pub fn long_term(&self) -> u32 {
        match self {
            Enc::Nv(e) => e.long_term(),
            Enc::Va(_) => 0,
        }
    }

    /// With VA-API the encoder is opened afresh, so the next frame is a keyframe.
    pub fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        match self {
            Enc::Nv(e) => e.set_bitrate(bitrate),
            Enc::Va(e) => e.set_bitrate(bitrate),
        }
    }

    /// Whether [`Self::set_tuning`] applies live changes without reopening the encoder.
    pub fn supports_live_tuning(&self) -> bool {
        matches!(self, Enc::Nv(_))
    }

    /// Update live-adjustable WAN tuning (VBV divisor, Spatial AQ, first-keyframe scale).
    /// VA-API configures its low-latency VBV and depth at open time (`vaapi::open_tuned`) and
    /// preserves both across live `set_bitrate` reopens, so `set_tuning` is a no-op there.
    pub fn set_tuning(&mut self, tuning: &WanEncodeTuning) -> Result<()> {
        match self {
            Enc::Nv(e) => e.set_tuning(tuning),
            Enc::Va(_) => Ok(()),
        }
    }

    pub fn invalidate(&mut self, timestamp: u64) -> Result<()> {
        match self {
            Enc::Nv(e) => e.invalidate(timestamp),
            Enc::Va(_) => bail!("VA-API can't drop references"),
        }
    }

    pub fn encode_scaled(&mut self, slot: usize, timestamp: u64, how: How, vbv_scale: f32) -> Result<Made<'_>> {
        match self {
            Enc::Nv(e) => e.encode_scaled(slot, timestamp, how, vbv_scale),
            Enc::Va(e) => {
                let (data, key) = e.encode(slot, timestamp, how.idr)?;
                Ok(Made { data, key, marked: None, referred: 0, qp: 0 })
            }
        }
    }
}

/// How long a step took, frame by frame, in tenths of a millisecond (up to 100 ms), for the
/// log at the end of a picture.
pub struct Times {
    tenths: Vec<u32>,
    n: u32,
}

impl Times {
    pub fn new() -> Self {
        Self { tenths: vec![0; 1001], n: 0 }
    }

    pub fn add(&mut self, since: std::time::Instant) {
        let t = (since.elapsed().as_secs_f64() * 10_000.0) as usize;
        self.tenths[t.min(1000)] += 1;
        self.n += 1;
    }

    /// The median, 99th percentile and the longest, in milliseconds, as text.
    pub fn summary(&self) -> String {
        if self.n == 0 {
            return "none".into();
        }
        let at = |q: f64| {
            let want = ((self.n - 1) as f64 * q) as u32;
            let mut seen = 0;
            for (i, c) in self.tenths.iter().enumerate() {
                seen += c;
                if seen > want {
                    return i as f64 / 10.0;
                }
            }
            100.0
        };
        format!("median {:.1} p99 {:.1} max {:.1} ms over {}", at(0.5), at(0.99), at(1.0), self.n)
    }
}

/// Set up the picture path for this host's GPU: the converter, the DMA-BUF layouts to offer
/// the compositor, and what the encoder thread opens its encoder from.
pub fn open(
    width: u32,
    height: u32,
    mode: Mode,
    fps: u32,
    bitrate: u32,
    slots: usize,
    tuning: &WanEncodeTuning,
) -> Result<(Conv, Vec<u64>, Opener)> {
    let codec = match mode.codec {
        control::Codec::Hevc => Codec::Hevc,
        control::Codec::Av1 => Codec::Av1,
    };
    let (conv, mut modifiers, opener) = match backend() {
        Backend::Nvenc { node, bus, .. } => {
            validate_nvenc_mode(mode)?;
            let chroma = match mode.chroma {
                control::Chroma::C420 => Chroma::C420,
                control::Chroma::C444 => Chroma::C444,
            };
            let mut conv = Converter::new_on_device_with_depth(node.as_deref(), width, height, chroma, mode.depth, slots).context("Vulkan converter")?;
            let modifiers = conv.modifiers()?;
            let pitch = conv.pitch;
            let inputs: Vec<(OwnedFd, u64)> = conv
                .slots
                .iter_mut()
                .map(|s| {
                    let raw = std::mem::replace(&mut s.fd, -1);
                    anyhow::ensure!(raw >= 0, "converter slot missing exported fd");
                    // SAFETY: `Converter` exported a fresh OPAQUE_FD per slot and we took
                    // sole ownership by replacing `s.fd` with `-1`.
                    Ok((unsafe { OwnedFd::from_raw_fd(raw) }, s.size))
                })
                .collect::<Result<_>>()?;
            (Conv::Nv(conv), modifiers, Opener::Nv { inputs, pitch, depth: mode.depth, bus: bus.clone() })
        }
        Backend::Vaapi { node, caps, .. } => {
            anyhow::ensure!(mode.chroma == control::Chroma::C420 && caps.encodes(codec, mode.depth), "{} doesn't encode {mode:?}", node.display());
            let modifiers = remoteman_gpu::modifiers_on(node)?;
            let (conv, enc) = vaapi::open_tuned(
                node,
                &vaapi::Config { codec, depth: mode.depth, width, height, fps, bitrate, slots },
                tuning,
            )?;
            (Conv::Va(conv), modifiers, Opener::Va(enc))
        }
    };
    // From the other card, only linear buffers: the one layout both cards read.
    if backend().across() {
        modifiers.retain(|&m| m == remoteman_gpu::cross::LINEAR);
    }
    anyhow::ensure!(!modifiers.is_empty(), "this GPU offers no DMA-BUF layout for the compositor's format");
    Ok((conv, modifiers, opener))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvenc_modes_advertise_8bit_sdr_420_only_and_never_444() {
        use control::{Chroma::*, Codec::*};
        let m = |codec, chroma, depth| Mode { codec, chroma, depth };
        let modes = modes_for_backend(&Backend::Nvenc { node: None, bus: None, name: "NVIDIA".into(), across: false });
        assert_eq!(
            modes,
            vec![
                m(Av1, C420, 10),
                m(Hevc, C444, 10),
                m(Hevc, C420, 10),
                m(Av1, C420, 8),
                m(Hevc, C420, 8),
            ]
        );
        assert!(!modes.contains(&m(Hevc, C444, 8)));
        assert!(!modes.contains(&m(Av1, C444, 8)));

        for &mode in &modes {
            assert!(validate_nvenc_mode(mode).is_ok(), "expected valid NVENC mode {mode:?}");
        }
        assert!(validate_nvenc_mode(m(Hevc, C444, 8)).is_err());
        assert!(validate_nvenc_mode(m(Av1, C444, 8)).is_err());
        assert!(validate_nvenc_mode(m(Av1, C444, 10)).is_err());
        assert!(validate_nvenc_mode(m(Hevc, C420, 12)).is_err());
    }

    #[test]
    fn vaapi_modes_advertise_8bit_only_for_supported_codecs() {
        use control::{Chroma::*, Codec::*};
        let m = |codec, chroma, depth| Mode { codec, chroma, depth };

        // HEVC-only GPU: never advertises AV1 8-bit or 10-bit, never 4:4:4.
        let hevc_only = Backend::Vaapi {
            node: PathBuf::from("/dev/dri/renderD128"),
            caps: Caps { hevc8: true, hevc10: true, av1_8: false, av1_10: false, convert: true, vendor: "test".into() },
            name: "test".into(),
            across: false,
        };
        assert_eq!(modes_for_backend(&hevc_only), vec![m(Hevc, C420, 10), m(Hevc, C420, 8)]);

        // AV1 + HEVC GPU: advertises both 10-bit and 8-bit 4:2:0 modes.
        let full = Backend::Vaapi {
            node: PathBuf::from("/dev/dri/renderD128"),
            caps: Caps { hevc8: true, hevc10: true, av1_8: true, av1_10: true, convert: true, vendor: "test".into() },
            name: "test".into(),
            across: false,
        };
        assert_eq!(
            modes_for_backend(&full),
            vec![m(Av1, C420, 10), m(Hevc, C420, 10), m(Av1, C420, 8), m(Hevc, C420, 8)]
        );

        // 8-bit-only GPU: advertises only 8-bit modes.
        let eight_only = Backend::Vaapi {
            node: PathBuf::from("/dev/dri/renderD128"),
            caps: Caps { hevc8: true, hevc10: false, av1_8: true, av1_10: false, convert: true, vendor: "test".into() },
            name: "test".into(),
            across: false,
        };
        assert_eq!(modes_for_backend(&eight_only), vec![m(Av1, C420, 8), m(Hevc, C420, 8)]);

        // Without video processor conversion, no modes are advertised.
        let no_vpp = Backend::Vaapi {
            node: PathBuf::from("/dev/dri/renderD128"),
            caps: Caps { hevc8: true, hevc10: true, av1_8: true, av1_10: true, convert: false, vendor: "test".into() },
            name: "test".into(),
            across: false,
        };
        assert!(modes_for_backend(&no_vpp).is_empty());
    }

    #[test]
    fn plan_choice_handles_modes_and_selectors() {
        let all = [
            Card { node: PathBuf::from("/dev/dri/renderD128"), vendor: Some(0x10de), bus: "0000:01:00.0".into(), name: "RTX 4090".into(), discrete: true },
            Card { node: PathBuf::from("/dev/dri/renderD129"), vendor: Some(0x10de), bus: "0000:0b:00.0".into(), name: "RTX 4070".into(), discrete: true },
        ];
        assert_eq!(plan_choice("auto", &all), TargetPlan::Auto);
        assert_eq!(plan_choice("discrete", &all), TargetPlan::Auto);
        assert_eq!(plan_choice("integrated", &all), TargetPlan::Integrated);
        assert_eq!(plan_choice("0000:0b:00.0", &all), TargetPlan::Explicit("0000:0b:00.0".into()));
        assert_eq!(plan_choice("/dev/dri/renderD128", &all), TargetPlan::Explicit("0000:01:00.0".into()));
        assert_eq!(plan_choice("renderD129", &all), TargetPlan::Explicit("0000:0b:00.0".into()));
        assert_eq!(plan_choice("unknown", &all), TargetPlan::Auto);
    }

    /// On a computer with two cards: the cards as told apart, and whether each can read a
    /// linear picture made on the other (NVENC's converter on NVIDIA, VA-API elsewhere).
    /// `cargo test -p remoteman-agent across -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn across() {
        let all = cards::cards();
        for c in &all {
            println!("{} vendor {:#06x} {} {}", c.node.display(), c.vendor.unwrap_or(0), c.bus, if c.discrete { "discrete" } else { "integrated" });
        }
        println!("compositor's (Mutter's rule): {:?}", primary());
        for from in &all {
            for to in all.iter().filter(|c| c.bus != from.bus) {
                let tried = if to.vendor == Some(cards::NVIDIA) { try_nvenc_across(from, to) } else { try_vaapi_across(from, to) };
                println!("{} -> {}: {:?}", from.node.display(), to.node.display(), tried.map_err(|e| format!("{e:#}")));
            }
        }
    }
}
