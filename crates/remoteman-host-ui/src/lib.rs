//! Remoteman Host's window, the same on every system: the unified title bar (Overview, Devices,
//! Settings), the three pages, the news line and the dialogs, in Guesthouse's look with the design's
//! words (docs/design/windows/Host*.dc.html).
//!
//! Each system's app keeps its own state and its own way to its host. It fills in a `Host` with
//! what its host says, adds what only it has as `Extras` in fixed places on the pages, and gets
//! back what its owner did as a `Do`. What one host can't do is left out (`None`), not drawn off.

mod look;
mod relay_card;
mod view;
mod words;

pub use look::{Look, look_of};
pub use view::{Card, Extras, Frame, body, dialog_words, on, on_switch, overlays, state_pill, title_bar, value};
pub use words::{code, sentence, short_key};

use std::rc::Rc;

use gpui::{App, Window};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Sharing,
    Devices,
    About,
}

impl Page {
    pub fn tag(self) -> &'static str {
        match self {
            Page::Sharing => "sharing",
            Page::Devices => "devices",
            Page::About => "about",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Page> {
        match tag {
            "sharing" => Some(Page::Sharing),
            "devices" => Some(Page::Devices),
            "about" => Some(Page::About),
            _ => None,
        }
    }
}

/// Whether the host can be reached, and whether it shares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Not asked yet.
    Asking,
    /// It can't be reached, or didn't start: a word or two for the sidebar, a title and a sentence
    /// on why and what to do for the page, and whether turning sharing on may start it.
    Down { pill: String, title: String, words: String, startable: bool },
    Paused,
    Sharing,
}

/// A paired device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub fingerprint: String,
    pub connected: bool,
    /// It joined another device's session.
    pub joined: bool,
    /// It may see but not control this computer.
    pub view_only: bool,
    /// What it may do, where the host lets each device be set apart: switches under its row.
    pub permissions: Option<Permissions>,
}

/// What one paired device may do on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    /// Control it; off, the device only watches ("View only").
    pub input: bool,
    pub clipboard: bool,
    pub files: bool,
    pub sound: bool,
    pub mic: bool,
    pub camera: bool,
}

/// One of a device's permissions, as `Do::Permit` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permit {
    /// "View only": on takes away `input`.
    ViewOnly,
    Clipboard,
    Files,
    Sound,
    Mic,
    Camera,
}

impl Permit {
    /// The word the hosts use for it.
    pub fn word(self) -> &'static str {
        match self {
            Permit::ViewOnly => "view-only",
            Permit::Clipboard => "clipboard",
            Permit::Files => "files",
            Permit::Sound => "sound",
            Permit::Mic => "mic",
            Permit::Camera => "camera",
        }
    }
}

/// The host's updates, as a host that looks for them says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Update {
    /// The host's own version.
    pub version: String,
    /// `off`, `check` or `install` (installs by itself).
    pub mode: String,
    /// The host's command line decides it (`--updates`), not the owner's switch.
    pub said: bool,
    /// `not-yet`, `checking`, `up-to-date`, `available`, `downloading`, `installing`, `updated`
    /// or `failed`.
    pub state: String,
    /// The state as the host says it: "0.1.8 available", "failed: why".
    pub words: String,
    /// The newer version found.
    pub newer: Option<String>,
    /// This host can install it; if not, why not.
    pub can_install: bool,
    pub why_not: String,
}

impl Update {
    /// Busy looking, downloading or installing: nothing more to ask meanwhile.
    pub fn busy(&self) -> bool {
        matches!(self.state.as_str(), "checking" | "downloading" | "installing")
    }
}

/// Self-hosted WAN relay configuration and live registration state for the host UI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayDisplay {
    pub addr: String,
    pub tls_addr: String,
    pub tls_cert_fp: String,
    pub has_token: bool,
    /// `"off"`, `"connecting"`, `"connected"`, `"connected_tls"`, or `"error"`.
    pub state: String,
    pub observed: Option<String>,
    pub error: Option<String>,
    /// Active lead client's path label when connected (`"Direct"`, `"Relayed (UDP)"`, etc.).
    pub client_path: Option<String>,
    pub restart_needed: bool,
}

/// What the window shows of the host. A setting this host doesn't have is `None`, and its row
/// isn't drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    /// What this computer is called in the words: "PC", "computer", "Mac".
    pub machine: &'static str,
    /// This computer's name as devices are told it.
    pub name: String,
    pub reach: Reach,
    /// The host can be asked to change its settings now (it runs, and answers).
    pub settable: bool,
    /// How things stand in a title and a few lines, as the icon's menu says it too.
    pub status: Option<(String, Vec<String>)>,
    /// A device is connected now.
    pub connected: bool,
    /// Pairing is open for one new device.
    pub pairing: bool,
    /// Files can be sent to the connected device.
    pub can_send_file: bool,
    /// The paired devices, while the host can say them.
    pub devices: Option<Vec<Device>>,
    pub clipboard: Option<bool>,
    pub files: Option<bool>,
    /// What a second device that connects does: 0 takes over, 1 watches, 2 controls too.
    pub second_device: Option<usize>,
    pub lock_on_leave: Option<bool>,
    pub speakers: Option<bool>,
    pub notify: Option<bool>,
    /// The app keeps `notify` itself, so it can be changed while the host is off.
    pub notify_here: bool,
    /// The last connections, newest first, as a title and a line; `None` where the host keeps none.
    pub connections: Option<Vec<(String, String)>>,
    /// How devices reach this computer, and its key's fingerprint, while the host can say them.
    pub address: Option<String>,
    pub fingerprint: Option<String>,
    /// Optional WAN relay status & configuration.
    pub relay: Option<RelayDisplay>,
    /// About: what the host is, and how it runs now.
    pub about: String,
    pub host_line: String,
    pub update: Option<Update>,
}

impl Host {
    /// A host not asked yet.
    pub fn asking(machine: &'static str, name: String) -> Host {
        Host {
            machine,
            name,
            reach: Reach::Asking,
            settable: false,
            status: None,
            connected: false,
            pairing: false,
            can_send_file: false,
            devices: None,
            clipboard: None,
            files: None,
            second_device: None,
            lock_on_leave: None,
            speakers: None,
            notify: None,
            notify_here: false,
            connections: None,
            address: None,
            fingerprint: None,
            relay: None,
            about: String::new(),
            host_line: String::new(),
            update: None,
        }
    }

    pub fn sharing(&self) -> bool {
        self.reach == Reach::Sharing
    }
}

/// A dialog over the window. One at a time, the pairing question first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    /// A new device wants to pair: its name, the code it shows, and its key where the host says it.
    Pair { name: String, code: String, key: Option<String> },
    Revoke { name: String },
    /// Installing an update while `device` is connected.
    Install { newer: String, device: String },
}

/// What the owner did in the window.
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    Page(Page),
    NewsClosed,
    /// A drop-down opened (its id) or closed.
    Menu(Option<String>),
    /// The window's look changed; the app keeps it (`Look::save`).
    Look(Look),
    Share(bool),
    /// Pairing opened (true) or closed.
    Pair(bool),
    Disconnect,
    SendFile,
    /// Revoke… on the device with this fingerprint, and the answer to its question.
    Revoke(String),
    Revoked(bool),
    /// The pairing question: pair (true) or refuse.
    Answer(bool),
    Install,
    Installed(bool),
    CheckUpdates,
    AutoUpdate(bool),
    Clipboard(bool),
    Files(bool),
    SecondDevice(usize),
    LockOnLeave(bool),
    Speakers(bool),
    Notify(bool),
    /// Copy the full 64-hex host key fingerprint for WAN pairing.
    CopyFingerprint,
    /// Open or clear the self-hosted WAN relay configuration.
    EditRelay,
    ClearRelay,
    /// One of a paired device's permissions (by its fingerprint) switched.
    Permit(String, Permit, bool),
}

/// Where what the owner does goes: the app's own handler.
pub type Act = Rc<dyn Fn(Do, &mut Window, &mut App)>;
