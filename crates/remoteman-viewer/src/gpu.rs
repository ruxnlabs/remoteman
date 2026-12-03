//! Which graphics card the viewer draws and decodes on.
//!
//! On a laptop with two cards the compositor composes on the integrated one, and a program
//! draws there too unless it is started on the other ("render offload", as games are). The
//! viewer starts itself on the discrete card unless the integrated one was chosen in
//! Preferences (`graphics-card`, or `REMOTEMAN_GPU=discrete|integrated`): it sets, before GTK
//! starts, what switcheroo-control would set for "Launch using Discrete Graphics Card". The
//! decoder then goes on the card the window is drawn on, so pictures reach the screen
//! without crossing cards: NVDEC drawn by OpenGL on an NVIDIA card, VA-API elsewhere.
//!
//! Which card the compositor composes on (its "main device") comes from Wayland's DMA-BUF
//! feedback. Where that is a discrete card already (a desktop whose graphics card drives the
//! screens) nothing is set and nothing changes. Discrete or integrated is what each card's
//! Vulkan driver says, so this holds for NVIDIA, AMD and Intel Arc cards alike.

use std::sync::OnceLock;

use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{zwp_linux_dmabuf_feedback_v1 as feedback, zwp_linux_dmabuf_v1 as dmabuf};

pub use remoteman_gpu::cards::{Card, NVIDIA};

/// Which card the viewer runs on where there are two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Choice {
    #[default]
    Discrete,
    Integrated,
}

impl Choice {
    pub fn key(self) -> &'static str {
        match self {
            Choice::Discrete => "discrete",
            Choice::Integrated => "integrated",
        }
    }

    pub fn from_key(key: &str) -> Self {
        if key == "integrated" { Choice::Integrated } else { Choice::Discrete }
    }
}

/// The card the program was started on by [`start_on`], when it isn't the compositor's.
static OFFLOADED: OnceLock<Option<Card>> = OnceLock::new();

/// The variables that start a program on another card, as switcheroo-control sets them.
const OFFLOAD_VARS: [&str; 4] = ["__NV_PRIME_RENDER_OFFLOAD", "__GLX_VENDOR_LIBRARY_NAME", "__VK_LAYER_NV_optimus", "DRI_PRIME"];

/// Start this program on the discrete card, unless `choice` (or `REMOTEMAN_GPU`) says the
/// integrated one, the compositor already composes on a discrete card, there is no other card,
/// or whoever started the program chose a card themselves (the variables above are set).
/// Call before GTK starts and before any other thread.
pub fn start_on(choice: Choice) {
    let choice = std::env::var("REMOTEMAN_GPU").map_or(choice, |v| Choice::from_key(&v));
    let offloaded = (|| {
        if choice == Choice::Integrated || OFFLOAD_VARS.iter().any(|v| std::env::var_os(v).is_some()) {
            return None;
        }
        let all = remoteman_gpu::cards::cards();
        let main = all.iter().find(|c| Some(&c.bus) == compositor_card().map(|m| &m.bus))?;
        let other = remoteman_gpu::cards::discrete_instead_of(main, &all)?;
        let vars = offload_vars(&other);
        for (k, v) in &vars {
            // SAFETY: called before GTK and before any other thread starts.
            unsafe { std::env::set_var(k, v) };
        }
        eprintln!("remoteman: started on {} rather than the desktop's {} ({vars:?})", other.node.display(), main.node.display());
        Some(other)
    })();
    let _ = OFFLOADED.set(offloaded);
}

fn offload_vars(card: &Card) -> Vec<(&'static str, String)> {
    if card.vendor == Some(NVIDIA) {
        vec![("__NV_PRIME_RENDER_OFFLOAD", "1".into()), ("__GLX_VENDOR_LIBRARY_NAME", "nvidia".into()), ("__VK_LAYER_NV_optimus", "NVIDIA_only".into())]
    } else {
        vec![("DRI_PRIME", format!("pci-{}", card.bus.replace([':', '.'], "_")))]
    }
}

/// Whether this computer has more than one graphics card (for Preferences to offer a choice).
/// Without asking Vulkan, which would wake a sleeping card.
pub fn has_two() -> bool {
    std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("renderD")).count() > 1
}

/// The card the window is drawn on: the one [`start_on`] started the program on, else the
/// compositor's. `None` when not known.
pub fn drawing_card() -> Option<&'static Card> {
    match OFFLOADED.get() {
        Some(Some(c)) => Some(c),
        _ => compositor_card(),
    }
}

/// The card the compositor composes on, asked once. `None` without Wayland, without a
/// compositor that tells (DMA-BUF feedback, version 4), or for a card with no render node.
pub fn compositor_card() -> Option<&'static Card> {
    static CARD: OnceLock<Option<Card>> = OnceLock::new();
    CARD.get_or_init(|| {
        let card = main_device().and_then(|dev| remoteman_gpu::cards::card_of(major(dev), minor(dev), &remoteman_gpu::cards::cards_quietly()));
        match &card {
            Some(c) => eprintln!("remoteman: the desktop is drawn on {} (vendor {:#06x})", c.node.display(), c.vendor.unwrap_or(0)),
            None => eprintln!("remoteman: the compositor didn't say which graphics card it draws on"),
        }
        card
    })
    .as_ref()
}

#[derive(Default)]
struct State {
    dmabuf: Option<dmabuf::ZwpLinuxDmabufV1>,
    main: Option<u64>,
    done: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(state: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            // Feedback, and with it the main device, came in version 4.
            if interface == "zwp_linux_dmabuf_v1" && version >= 4 {
                state.dmabuf = Some(registry.bind(name, 4, qh, ()));
            }
        }
    }
}

impl Dispatch<dmabuf::ZwpLinuxDmabufV1, ()> for State {
    fn event(_: &mut Self, _: &dmabuf::ZwpLinuxDmabufV1, _: dmabuf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<feedback::ZwpLinuxDmabufFeedbackV1, ()> for State {
    fn event(state: &mut Self, _: &feedback::ZwpLinuxDmabufFeedbackV1, event: feedback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            // A dev_t, in this computer's byte order.
            feedback::Event::MainDevice { device } => state.main = device.get(..8).and_then(|b| b.try_into().ok()).map(u64::from_ne_bytes),
            feedback::Event::Done => state.done = true,
            // The format table's descriptor is closed as it is dropped.
            _ => {}
        }
    }
}

/// The compositor's main device, on a connection of its own (the decoder asks from its own
/// thread, and GTK's connection belongs to the main one).
fn main_device() -> Option<u64> {
    let connection = Connection::connect_to_env().ok()?;
    let mut queue = connection.new_event_queue::<State>();
    let handle = queue.handle();
    let _registry = connection.display().get_registry(&handle, ());
    let mut state = State::default();
    queue.roundtrip(&mut state).ok()?;
    let manager = state.dmabuf.clone()?;
    let fb = manager.get_default_feedback(&handle, ());
    for _ in 0..4 {
        if state.done {
            break;
        }
        queue.roundtrip(&mut state).ok()?;
    }
    fb.destroy();
    manager.destroy();
    let _ = queue.flush();
    state.main
}

fn major(dev: u64) -> u64 {
    ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0xfff)
}

fn minor(dev: u64) -> u64 {
    ((dev >> 12) & 0xffff_ff00) | (dev & 0xff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn dev_t_halves() {
        // makedev(226, 128) and makedev(226, 0), as glibc packs them.
        assert_eq!((major(0xe280), minor(0xe280)), (226, 128));
        assert_eq!((major(0xe200), minor(0xe200)), (226, 0));
        // makedev(226, 0x1234): a minor above 255 has its high bits further up.
        assert_eq!((major(0x120_e234), minor(0x120_e234)), (226, 0x1234));
    }

    #[test]
    fn offload() {
        let card = |vendor, bus: &str| Card { node: PathBuf::from("/dev/dri/renderD129"), vendor: Some(vendor), bus: bus.into(), discrete: true };
        assert_eq!(offload_vars(&card(0x1002, "0000:03:00.0")), vec![("DRI_PRIME", "pci-0000_03_00_0".to_string())]);
        assert_eq!(offload_vars(&card(0x8086, "0000:03:00.0")), vec![("DRI_PRIME", "pci-0000_03_00_0".to_string())]);
        assert_eq!(offload_vars(&card(NVIDIA, "0000:01:00.0"))[0], ("__NV_PRIME_RENDER_OFFLOAD", "1".to_string()));
    }
}
