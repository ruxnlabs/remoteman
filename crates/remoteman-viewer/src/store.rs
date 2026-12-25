//! What the viewer remembers, in the state folder: the paired computers (`viewer-computers`)
//! and the preferences (`viewer-settings`). Both are plain `key=value` lines.
//!
//! The keys themselves are the core's: `client/hosts/<address>` holds the fingerprint of the
//! computer at that address, and a computer without that file isn't paired as far as the core
//! is concerned. So forgetting a computer deletes its file, and a new address moves it.

use std::path::{Path, PathBuf};

use remoteman_core::wan_input::{GamingModePolicy, GamingPlanInput, compute_gaming_plan};
use remoteman_core::{Chroma, Codec, Display, Message, Mode, Placement, Side};

use crate::PLACEMENTS;

/// Which stream to ask for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Quality {
    /// The decoders in their usual order.
    Automatic,
    /// Full colour detail (4:4:4) first, which keeps small text sharp.
    Sharp,
    Hevc,
    Av1,
}

impl Quality {
    pub fn key(self) -> &'static str {
        match self {
            Quality::Automatic => "auto",
            Quality::Sharp => "sharp",
            Quality::Hevc => "hevc",
            Quality::Av1 => "av1",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key {
            "sharp" => Quality::Sharp,
            "hevc" => Quality::Hevc,
            "av1" => Quality::Av1,
            _ => Quality::Automatic,
        }
    }

    /// The decoders to offer, most wanted first: the chosen codec in front, the rest behind it
    /// in case the computer can't make that one.
    pub fn order(self, decoders: &[Mode]) -> Vec<Mode> {
        let mut out = decoders.to_vec();
        let full = |m: &Mode| m.chroma == Chroma::C444;
        match self {
            Quality::Automatic => out,
            Quality::Sharp => {
                // A stable sort: the 4:4:4 ones first, the rest as they were.
                out.sort_by_key(|m| !full(m));
                out
            }
            Quality::Hevc | Quality::Av1 => {
                let codec = if self == Quality::Hevc { Codec::Hevc } else { Codec::Av1 };
                // Keep 4:4:4 last when a 4:2:0 codec was asked for; chosen codec in front.
                out.sort_by_key(full);
                out.sort_by_key(|m| m.codec != codec || full(m));
                out
            }
        }
    }
}

fn placement_key(p: Placement) -> &'static str {
    PLACEMENTS.iter().find(|x| x.0 == p).map_or("extend", |x| x.1)
}

fn placement_from_key(key: &str) -> Option<Placement> {
    PLACEMENTS.iter().find(|x| x.1 == key).map(|x| x.0)
}

#[derive(Clone, Debug)]
pub struct Computer {
    pub name: String,
    /// `host:port`, exactly as the core is given it.
    pub address: String,
    /// What the computer said it runs, the last time it answered.
    pub os: String,
    /// When it was paired and last used, in seconds since 1970 (0: not known, never).
    pub paired: i64,
    pub used: i64,
    pub placement: Placement,
    pub quality: Quality,
    /// What a session with this computer starts with.
    pub media: Media,
    /// Only into a session that is already running there: never its login screen.
    pub attach_only: bool,
    /// Which side of the computer's other displays a second display here is put on.
    pub second_side: Side,
    /// The most lines of picture to ask this computer for (0: this screen's own). Fewer
    /// pixels are encoded sooner: a computer whose encoder can't keep up with this screen at
    /// its full size is quicker with a smaller picture, which is scaled up here.
    pub max_height: u32,
    /// The most the picture may use, in Mbit/s, asked of the computer when a session starts
    /// (0: the computer's own choice). More is a cleaner picture in fast movement on a link
    /// that carries it; a still desktop uses little whatever this says.
    pub bitrate: u32,
    /// A computer that can (it lists `adapt`) may send a picture smaller than the display it
    /// was asked for while its encoder can't keep up with the rate asked for. Off: the
    /// picture stays at the display's size, however long a frame then takes.
    pub adapt: bool,
    /// The hardware addresses of its network cards, as it last advertised them on this
    /// network (comma-separated; empty: never seen): what waking it needs.
    pub cards: String,
    /// Optional per-computer WAN relay override (empty = use global setting).
    pub relay: remoteman_core::RelayConfig,
    /// Expected 64-hex host key fingerprint for first-time WAN pairing.
    pub expect_fingerprint: Option<String>,
}

/// What a session starts with switched on: the computer's sound played here, this device's
/// microphone and camera lent to it, one clipboard for both.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Media {
    pub sound: bool,
    pub microphone: bool,
    pub camera: bool,
    pub clipboard: bool,
}

impl Media {
    const KEYS: [&str; 4] = ["sound", "microphone", "camera", "clipboard"];

    fn field(&mut self, key: &str) -> Option<&mut bool> {
        match key {
            "sound" => Some(&mut self.sound),
            "microphone" => Some(&mut self.microphone),
            "camera" => Some(&mut self.camera),
            "clipboard" => Some(&mut self.clipboard),
            _ => None,
        }
    }

    fn lines(mut self) -> String {
        Self::KEYS.iter().map(|k| format!("{k}={}\n", if *self.field(k).unwrap() { "yes" } else { "no" })).collect()
    }
}

/// A key on this keyboard that can stand in for another.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Stand {
    /// The key itself.
    Own,
    RightAlt,
    RightCtrl,
    CapsLock,
}

impl Stand {
    pub const ALL: [(Stand, &str, &str); 4] = [(Stand::Own, "own", ""), (Stand::RightAlt, "right-alt", "Right Alt"), (Stand::RightCtrl, "right-ctrl", "Right Ctrl"), (Stand::CapsLock, "caps-lock", "Caps Lock")];

    fn from_key(key: &str) -> Self {
        Self::ALL.iter().find(|s| s.1 == key).map_or(Stand::Own, |s| s.0)
    }

    fn key(self) -> &'static str {
        Self::ALL.iter().find(|s| s.0 == self).map_or("own", |s| s.1)
    }

    /// The key's USB usage.
    fn usage(self) -> Option<u16> {
        match self {
            Stand::Own => None,
            Stand::RightAlt => Some(0xE6),
            Stand::RightCtrl => Some(0xE4),
            Stand::CapsLock => Some(0x39),
        }
    }
}

/// How keys, the pointer and touches are sent.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Input {
    /// The key that acts as Super on the computer, and the one that acts as Ctrl.
    pub super_key: Stand,
    pub ctrl_key: Stand,
    /// On a Mac, Ctrl on this keyboard is Command there (and Super is Ctrl), so Ctrl+C copies.
    pub ctrl_as_command: bool,
    /// The wheel and the touchpad scroll the other way on the computer.
    pub scroll_reversed: bool,
    /// The pointer is this window's own, wearing the computer's cursor; otherwise the
    /// computer draws it into the picture.
    pub draw_pointer: bool,
    /// The pointer is held in the window and its raw movement sent.
    pub capture: bool,
    /// Touchscreen touches are sent as touches, not as a pointer.
    pub touch: bool,
    /// Game controllers held here go to the computer while its session has the keyboard.
    pub gamepad: bool,
}

impl Default for Input {
    fn default() -> Self {
        Self { super_key: Stand::Own, ctrl_key: Stand::Own, ctrl_as_command: false, scroll_reversed: false, draw_pointer: true, capture: false, touch: false, gamepad: true }
    }
}

impl Input {
    /// The usage to send for a key on this keyboard, for a computer that runs `os`.
    pub fn map(&self, usage: u16, os: &str) -> u16 {
        const LEFT_CTRL: u16 = 0xE0;
        const LEFT_SUPER: u16 = 0xE3;
        const RIGHT_CTRL: u16 = 0xE4;
        const RIGHT_SUPER: u16 = 0xE7;
        let mut usage = usage;
        // A stand-in first: it is then Super or Ctrl like the real one.
        if self.super_key.usage() == Some(usage) {
            usage = LEFT_SUPER;
        } else if self.ctrl_key.usage() == Some(usage) {
            usage = LEFT_CTRL;
        }
        let mac = matches!(os.to_ascii_lowercase().as_str(), "macos" | "mac" | "darwin");
        if self.ctrl_as_command && mac {
            usage = match usage {
                LEFT_CTRL => LEFT_SUPER,
                RIGHT_CTRL => RIGHT_SUPER,
                LEFT_SUPER => LEFT_CTRL,
                RIGHT_SUPER => RIGHT_CTRL,
                other => other,
            };
        }
        usage
    }
}

pub struct Settings {
    /// The placement last used, for a computer that isn't in the list.
    pub placement: Placement,
    /// No title bar while connected; it comes out at the top edge.
    pub hover_bar: bool,
    /// The figures over the picture.
    pub figures: bool,
    /// Go to full screen when a session starts.
    pub fullscreen: bool,
    /// Super, Alt+Tab and the like go to the other computer.
    pub shortcuts: bool,
    /// The quality a newly paired computer starts with.
    pub quality: Quality,
    /// What a newly paired computer's sessions start with.
    pub media: Media,
    pub input: Input,
    /// Ask for this display's own refresh rate (up to 240); otherwise 60.
    pub match_refresh: bool,
    /// Where files from a computer go; empty: the Downloads folder.
    pub folder: String,
    /// The graphics card to run on where there are two (from the next start).
    pub graphics: crate::gpu::Choice,
    /// When pictures are shown: at the next refresh, or at once (tearing, in full screen).
    pub timing: crate::present::Timing,
    /// Let the display's refresh follow the pictures, where the compositor and display can.
    pub variable_refresh: bool,
    /// HDR pictures, when the computer offers them and the screen is in HDR.
    pub hdr: bool,
    /// How the app's own window looks: light or dark, what is behind it, its accent colour.
    pub look: Look,
    /// Global self-hosted WAN relay configuration.
    pub relay: remoteman_core::RelayConfig,
}

/// The window's look, as the keys of `remoteman_ui`'s theme (`theme.rs`): kept as chosen, and
/// made a palette by the window.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Look {
    pub theme: usize,
    pub backdrop: usize,
    pub accent: usize,
}

impl Look {
    /// Each choice's keys (in the settings file, and for the window) and names, the first the default.
    pub const THEMES: [(&str, &str); 3] = remoteman_ui::theme::LOOK_THEMES;
    pub const BACKDROPS: [(&str, &str); 3] = remoteman_ui::theme::LOOK_BACKDROPS;
    pub const ACCENTS: [(&str, &str); 3] = remoteman_ui::theme::LOOK_ACCENTS;

    fn at(list: &[(&str, &str)], key: &str) -> usize {
        list.iter().position(|(k, _)| *k == key).unwrap_or(0)
    }
}

pub struct Store {
    dir: PathBuf,
    pub computers: Vec<Computer>,
    pub settings: Settings,
}

/// The address as the core wants it: with the usual port if none was given.
pub fn with_port(address: &str) -> String {
    let address = address.trim();
    if address.contains(':') { address.to_owned() } else { format!("{address}:{}", remoteman_core::PORT) }
}

/// The address without its port, for showing: `studio:7791` is `studio`.
pub fn host_part(address: &str) -> &str {
    address.rsplit_once(':').map_or(address, |(h, _)| h)
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl Store {
    pub fn load(dir: &Path) -> Self {
        let text = std::fs::read_to_string(dir.join("viewer-settings")).unwrap_or_default();
        let get = |key: &str| text.lines().find_map(|l| l.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v.to_owned()));
        let yes = |key: &str, otherwise: bool| get(key).map_or(otherwise, |v| v == "yes");
        let settings = Settings {
            placement: get("placement").and_then(|v| placement_from_key(&v)).unwrap_or(Placement::Extend),
            hover_bar: yes("hover-bar", false),
            figures: yes("figures", false),
            fullscreen: yes("fullscreen", false),
            shortcuts: yes("shortcuts", true),
            quality: Quality::from_key(&get("quality").unwrap_or_default()),
            match_refresh: yes("match-refresh", true),
            folder: get("folder").unwrap_or_default(),
            graphics: crate::gpu::Choice::from_key(&get("graphics-card").unwrap_or_default()),
            timing: crate::present::Timing::from_key(&get("picture-timing").unwrap_or_default()),
            variable_refresh: yes("variable-refresh", true),
            hdr: yes("hdr", true),
            look: Look {
                theme: Look::at(&Look::THEMES, &get("theme").unwrap_or_default()),
                backdrop: Look::at(&Look::BACKDROPS, &get("backdrop").unwrap_or_default()),
                accent: Look::at(&Look::ACCENTS, &get("accent").unwrap_or_default()),
            },
            media: Media { sound: yes("sound", false), microphone: yes("microphone", false), camera: yes("camera", false), clipboard: yes("clipboard", false) },
            relay: remoteman_core::RelayConfig {
                addr: get("relay_addr").unwrap_or_default(),
                tls_addr: get("relay_tls").filter(|s| !s.is_empty()),
                tls_cert_fp: get("relay_tls_fp").filter(|s| !s.is_empty()),
                token: get("relay_token").filter(|s| !s.is_empty()),
            }.normalized(),
            input: Input {
                super_key: Stand::from_key(&get("super-key").unwrap_or_default()),
                ctrl_key: Stand::from_key(&get("ctrl-key").unwrap_or_default()),
                ctrl_as_command: yes("ctrl-as-command", false),
                scroll_reversed: yes("scroll-reversed", false),
                draw_pointer: yes("draw-pointer", true),
                capture: yes("capture-pointer", false),
                touch: yes("touch", false),
                gamepad: yes("game-controllers", true),
            },
        };
        let mut store = Self { dir: dir.to_owned(), computers: Vec::new(), settings };
        match std::fs::read_to_string(dir.join("viewer-computers")) {
            Ok(text) => {
                for line in text.lines() {
                    if line == "[computer]" {
                        store.computers.push(Computer { name: String::new(), address: String::new(), os: String::new(), paired: 0, used: 0, placement: Placement::Extend, quality: Quality::Automatic, media: Media::default(), cards: String::new(), attach_only: false, second_side: Side::Right, max_height: 0, bitrate: 0, adapt: true, relay: Default::default(), expect_fingerprint: None });
                        continue;
                    }
                    let (Some(c), Some((key, value))) = (store.computers.last_mut(), line.split_once('=')) else { continue };
                    match key {
                        "name" => c.name = value.to_owned(),
                        "address" => c.address = value.to_owned(),
                        "os" => c.os = value.to_owned(),
                        "paired" => c.paired = value.parse().unwrap_or(0),
                        "used" => c.used = value.parse().unwrap_or(0),
                        "placement" => c.placement = placement_from_key(value).unwrap_or(Placement::Extend),
                        "quality" => c.quality = Quality::from_key(value),
                        "cards" => c.cards = value.to_owned(),
                        "way-in" => c.attach_only = value == "attach",
                        "bitrate" => c.bitrate = value.parse().unwrap_or(0),
                        "smaller-picture" => c.adapt = value != "no",
                        "picture-lines" => c.max_height = picture_lines(value),
                        "second-side" => c.second_side = SIDES.iter().find(|(_, key)| *key == value).map_or(Side::Right, |(side, _)| *side),
                        "relay_addr" => c.relay.addr = value.to_owned(),
                        "relay_tls" => c.relay.tls_addr = (!value.is_empty()).then(|| value.to_owned()),
                        "relay_tls_fp" => c.relay.tls_cert_fp = (!value.is_empty()).then(|| value.to_owned()),
                        "expect_fingerprint" => c.expect_fingerprint = (!value.is_empty()).then(|| value.to_owned()),
                        other => {
                            if let Some(field) = c.media.field(other) {
                                *field = value == "yes";
                            }
                        }
                    }
                }
                store.computers.retain(|c| !c.address.is_empty());
                store.sort();
            }
            Err(_) => {
                // From before there was a list: the one address the first page remembered.
                let last = std::fs::read_to_string(dir.join("last-host")).unwrap_or_default();
                let last = last.trim();
                if !last.is_empty() && store.known(last).exists() {
                    let paired = std::fs::metadata(store.known(last)).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
                    store.computers.push(Computer { name: host_part(last).to_owned(), address: last.to_owned(), os: String::new(), paired, used: paired, placement: store.settings.placement, quality: store.settings.quality, media: store.settings.media, cards: String::new(), attach_only: false, second_side: Side::Right, max_height: WINDOW, bitrate: 0, adapt: true, relay: Default::default(), expect_fingerprint: None });
                }
            }
        }
        store
    }

    /// Where files from a computer go: the folder chosen, or Downloads.
    pub fn receive_folder(&self) -> PathBuf {
        if !self.settings.folder.is_empty() {
            return PathBuf::from(&self.settings.folder);
        }
        downloads()
    }

    /// Where the core keeps the fingerprint of the computer at this address.
    fn known(&self, address: &str) -> PathBuf {
        self.dir.join("client/hosts").join(address.replace([':', '/'], "_"))
    }

    /// The computer's key fingerprint, if this device is paired with it.
    pub fn key(&self, address: &str) -> Option<String> {
        remoteman_core::host_pin(&self.dir, address)
    }

    pub fn find(&self, address: &str) -> Option<&Computer> {
        self.computers.iter().find(|c| c.address == address)
    }

    /// Change one computer and save.
    pub fn update(&mut self, address: &str, change: impl FnOnce(&mut Computer)) {
        if let Some(c) = self.computers.iter_mut().find(|c| c.address == address) {
            change(c);
            self.save_computers();
        }
    }

    /// A session with this computer has just started: put it in the list, or note the use.
    pub fn ensure_computer(&mut self, address: &str, name: &str) {
        if self.find(address).is_none() {
            let label = if name.is_empty() { host_part(address) } else { name };
            self.computers.push(Computer { name: label.to_owned(), address: address.to_owned(), os: String::new(), paired: 0, used: 0, placement: Placement::Extend, quality: self.settings.quality, media: self.settings.media, cards: String::new(), attach_only: false, second_side: Side::Right, max_height: WINDOW, bitrate: 0, adapt: true, relay: Default::default(), expect_fingerprint: None });
            self.save_computers();
        }
    }

    pub fn used(&mut self, address: &str, host_name: &str, os: &str) {
        let now = now();
        match self.computers.iter_mut().find(|c| c.address == address) {
            Some(c) => {
                c.used = now;
                c.os = os.to_owned();
                // One that came from before there was a list has only its address for a name.
                if c.name == host_part(address) && !host_name.is_empty() {
                    c.name = host_name.to_owned();
                }
            }
            None => {
                let name = if host_name.is_empty() { host_part(address) } else { host_name };
                self.computers.push(Computer { name: name.to_owned(), address: address.to_owned(), os: os.to_owned(), paired: now, used: now, placement: Placement::Extend, quality: self.settings.quality, media: self.settings.media, cards: String::new(), attach_only: false, second_side: Side::Right, max_height: WINDOW, bitrate: 0, adapt: true, relay: Default::default(), expect_fingerprint: None });
            }
        }
        self.sort();
        self.save_computers();
    }

    /// A computer has just been paired: as `used`, but nothing has been used yet.
    pub fn paired(&mut self, address: &str, host_name: &str, os: &str) {
        let had = self.find(address).map(|c| c.used);
        self.used(address, host_name, os);
        let now = now();
        self.update(address, |c| {
            c.paired = now;
            c.used = had.unwrap_or(0);
        });
        self.sort();
        self.save_computers();
    }

    /// Forget a computer: out of the list, and its key with it, so it has to be paired again.
    pub fn forget(&mut self, address: &str) {
        let _ = remoteman_core::forget_host(&self.dir, address);
        self.computers.retain(|c| c.address != address);
        self.save_computers();
    }

    /// Give a computer a new address. Its key goes with it.
    pub fn readdress(&mut self, old: &str, new: &str) -> Result<(), String> {
        if old == new {
            return Ok(());
        }
        if self.find(new).is_some() {
            return Err("Another computer in the list has that address".into());
        }
        remoteman_core::rename_host(&self.dir, old, new)
            .map_err(|e| format!("Couldn't move the key: {e}"))?;
        self.update(old, |c| c.address = new.to_owned());
        Ok(())
    }

    /// Most recently used (or paired) first, as the list shows them.
    fn sort(&mut self) {
        self.computers.sort_by_key(|c| std::cmp::Reverse(c.used.max(c.paired)));
    }

    fn save_computers(&self) {
        let mut out = String::new();
        // One value a line: anything that would break that is left out of a name.
        let clean = |s: &str| s.replace(['\n', '\r'], " ");
        for c in &self.computers {
            out += &format!(
                "[computer]\nname={}\naddress={}\nos={}\npaired={}\nused={}\nplacement={}\nquality={}\ncards={}\nway-in={}\nsecond-side={}\npicture-lines={}\nbitrate={}\nsmaller-picture={}\n{}",
                clean(&c.name),
                clean(&c.address),
                clean(&c.os),
                c.paired,
                c.used,
                placement_key(c.placement),
                c.quality.key(),
                clean(&c.cards),
                if c.attach_only { "attach" } else { "any" },
                SIDES.iter().find(|(side, _)| *side == c.second_side).map_or("right", |(_, key)| key),
                picture_lines_key(c.max_height),
                c.bitrate,
                if c.adapt { "yes" } else { "no" },
                c.media.lines()
            );
            let r = c.relay.clone().normalized();
            if !r.addr.is_empty() { out += &format!("relay_addr={}\n", clean(&r.addr)); }
            if let Some(v) = r.tls_addr { out += &format!("relay_tls={}\n", clean(&v)); }
            if let Some(v) = r.tls_cert_fp { out += &format!("relay_tls_fp={}\n", clean(&v)); }
            if let Some(v) = &c.expect_fingerprint { out += &format!("expect_fingerprint={}\n", clean(v)); }
        }
        let _ = std::fs::create_dir_all(&self.dir);
        let _ = std::fs::write(self.dir.join("viewer-computers"), out);
    }

    pub fn save_settings(&self) {
        let s = &self.settings;
        let yes = |b: bool| if b { "yes" } else { "no" };
        let mut out = format!(
            "placement={}\nhover-bar={}\nfigures={}\nfullscreen={}\nshortcuts={}\nquality={}\n{}super-key={}\nctrl-key={}\nctrl-as-command={}\nscroll-reversed={}\ndraw-pointer={}\ncapture-pointer={}\ntouch={}\ngame-controllers={}\nmatch-refresh={}\ngraphics-card={}\npicture-timing={}\nvariable-refresh={}\nhdr={}\ntheme={}\nbackdrop={}\naccent={}\nfolder={}\n",
            placement_key(s.placement),
            yes(s.hover_bar),
            yes(s.figures),
            yes(s.fullscreen),
            yes(s.shortcuts),
            s.quality.key(),
            s.media.lines(),
            s.input.super_key.key(),
            s.input.ctrl_key.key(),
            yes(s.input.ctrl_as_command),
            yes(s.input.scroll_reversed),
            yes(s.input.draw_pointer),
            yes(s.input.capture),
            yes(s.input.touch),
            yes(s.input.gamepad),
            yes(s.match_refresh),
            s.graphics.key(),
            s.timing.key(),
            yes(s.variable_refresh),
            yes(s.hdr),
            Look::THEMES[s.look.theme].0,
            Look::BACKDROPS[s.look.backdrop].0,
            Look::ACCENTS[s.look.accent].0,
            s.folder.replace(['\n', '\r'], " ")
        );
        let r = s.relay.clone().normalized();
        if !r.addr.is_empty() { out += &format!("relay_addr={}\n", r.addr.replace(['\n', '\r'], " ")); }
        if let Some(v) = r.tls_addr { out += &format!("relay_tls={}\n", v.replace(['\n', '\r'], " ")); }
        if let Some(v) = r.tls_cert_fp { out += &format!("relay_tls_fp={}\n", v.replace(['\n', '\r'], " ")); }
        if let Some(v) = r.token { out += &format!("relay_token={}\n", v.replace(['\n', '\r'], " ")); }
        let _ = std::fs::create_dir_all(&self.dir);
        let _ = std::fs::write(self.dir.join("viewer-settings"), out);
    }
}

/// What a computer says it runs, as a name: `linux` is Linux.
pub fn os_name(os: &str) -> String {
    match os.to_ascii_lowercase().as_str() {
        "" => String::new(),
        "linux" => "Linux".into(),
        "macos" | "mac" | "darwin" => "macOS".into(),
        "windows" => "Windows".into(),
        "ios" => "iOS".into(),
        "ipados" => "iPadOS".into(),
        _ => os.to_owned(),
    }
}

/// A fingerprint as it is shown: the first `groups` groups of four, in capitals.
pub fn key_words(fingerprint: &str, groups: usize) -> String {
    let hex: Vec<char> = fingerprint.chars().filter(|c| c.is_ascii_hexdigit()).map(|c| c.to_ascii_uppercase()).collect();
    hex.chunks(4).take(groups).map(|g| g.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
}

/// The desktop's Downloads folder: XDG_DOWNLOAD_DIR in user-dirs.dirs (`"$HOME/Downloads"`),
/// else ~/Downloads.
fn downloads() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    let said = std::fs::read_to_string(config.join("user-dirs.dirs")).ok().and_then(|text| {
        text.lines().find_map(|l| l.trim().strip_prefix("XDG_DOWNLOAD_DIR=").map(|v| v.trim_matches('"').to_owned()))
    });
    match said {
        Some(v) if v.starts_with("$HOME/") => home.join(&v["$HOME/".len()..]),
        Some(v) if v.starts_with('/') => PathBuf::from(v),
        _ => home.join("Downloads"),
    }
}

/// This place's offset from UTC now, in seconds.
fn local_offset() -> i64 {
    let t = now() as libc::time_t;
    // SAFETY: localtime_r fills the structure given; both live through the call.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() { 0 } else { tm.tm_gmtoff }
    }
}

/// Days since 1970 to a date (the usual algorithm, from Howard Hinnant's notes).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// A moment as the design says it, to follow "used" or "paired": `today`, `yesterday`,
/// `3 days ago`, `12 November` (as on Windows).
pub fn when(unix: i64) -> String {
    let offset = local_offset();
    let day = |t: i64| (t + offset).div_euclid(86400);
    let (then, today) = (day(unix), day(now()));
    match today - then {
        i64::MIN..=0 => "today".into(),
        1 => "yesterday".into(),
        n @ 2..=6 => format!("{n} days ago"),
        _ => {
            let ((y, m, d), (this_year, _, _)) = (civil_from_days(then), civil_from_days(today));
            let month = MONTHS[(m - 1).clamp(0, 11) as usize];
            if y == this_year { format!("{d} {month}") } else { format!("{d} {month} {y}") }
        }
    }
}

/// The picture sizes a computer can be asked for, in the order they are offered: the most
/// lines (0: this screen's own) and what the choice is called.
pub const SIZES: [(u32, &str); 4] = [(0, "This screen's own"), (WINDOW, "The window's size"), (1440, "Up to 1440 lines"), (1080, "Up to 1080 lines")];

/// In place of a number of lines: a display of exactly the pixels the picture has in the
/// viewer's window, asked for again when the window has changed size ("window" in the file).
pub const WINDOW: u32 = 1;

/// A computer's picture size as the file has it. "0" is what every computer was saved with
/// before a new one was given the window's size, chosen or not: it is read as the window's
/// size, so that a computer paired back then follows the window as a new one does. The
/// screen's own size, once chosen, is saved as "screen" (which a viewer from before reads as
/// its 0).
fn picture_lines(value: &str) -> u32 {
    match value {
        "window" | "0" => WINDOW,
        "screen" => 0,
        lines => lines.parse().unwrap_or(WINDOW),
    }
}

fn picture_lines_key(most: u32) -> String {
    match most {
        0 => "screen".to_owned(),
        WINDOW => "window".to_owned(),
        lines => lines.to_string(),
    }
}

/// A screen of `width` by `height` pixels drawn at `scale`, as it is asked for when the
/// picture may have `most` lines at most (0: no limit): the same shape and the same desktop
/// (what was one point is still one point), with fewer pixels.
pub fn fit_lines(width: u32, height: u32, scale: f32, most: u32) -> (u32, u32, f32) {
    if most == 0 || most == WINDOW || height <= most {
        return (width, height, scale);
    }
    let by = most as f64 / height as f64;
    (((width as f64 * by).round() as u32) & !1, most & !1, (scale as f64 * by) as f32)
}

/// The sides a second display can sit on, in the order they are offered, with their names in
/// the file.
pub const SIDES: [(Side, &str); 4] = [(Side::Right, "right"), (Side::Left, "left"), (Side::Above, "above"), (Side::Below, "below")];

/// Saved session picture state captured when Gaming Mode 2.0 is turned on, so turning it off
/// restores the original display geometry, bitrate cap, and decoder preference order cleanly.
#[derive(Clone, Debug, PartialEq)]
pub struct GamingSnapshot {
    /// Original display to restore if Gaming Mode applied a WAN downscale.
    pub restore_display: Option<Display>,
    /// Original ordered decoder offer list from before Gaming Mode.
    pub original_decoders: Vec<Mode>,
    /// Active Gaming Mode bitrate ceiling in bits/s (enforced on WAN; used as the default when
    /// Automatic `0` is selected on LAN).
    pub ceiling_bps: u32,
    /// Whether the link RTT classified this Gaming Mode activation as WAN (`>= 8 ms`).
    pub is_wan: bool,
    /// Effective target bitrate sent on enable, in bits/s.
    pub active_bitrate_bps: u32,
    /// Downscaled `(width, height)` requested on WAN, if any.
    pub downscaled: Option<(u32, u32)>,
}

impl GamingSnapshot {
    /// Effective wire bitrate in bits/s for a live bitrate selection (`0` = automatic)
    /// while Gaming Mode is active: WAN clamps to `ceiling_bps`, while LAN preserves any
    /// explicit user override (including `200`/`300`/`500 Mb/s`) and defaults to
    /// `ceiling_bps` when automatic (`0`).
    pub fn effective_bitrate_bps(&self, megabits: u32) -> u32 {
        let raw_bps = megabits.saturating_mul(1_000_000);
        if raw_bps == 0 {
            self.ceiling_bps
        } else if self.is_wan {
            raw_bps.min(self.ceiling_bps)
        } else {
            raw_bps
        }
    }
}

/// Compute the live Gaming Mode 2.0 `Message::Configure` enable message and restore snapshot
/// via [`remoteman_core::wan_input::compute_gaming_plan`].
///
/// Returns `None` when no 4:2:0 decoder is available.
pub fn build_gaming_enable(
    base_display: Display,
    stream_format: Option<(u32, u32, u32)>,
    rtt_us: u64,
    user_bitrate_mbps: u32,
    available_decoders: &[Mode],
    original_decoders: Vec<Mode>,
    hdr_active: bool,
) -> Option<(Message, GamingSnapshot)> {
    let (width, height, refresh) = match stream_format {
        Some((w, h, r)) if w > 0 && h > 0 => (w, h, if r > 0 { r } else { base_display.refresh }),
        _ => (base_display.width, base_display.height, base_display.refresh),
    };
    let input = GamingPlanInput {
        width,
        height,
        refresh,
        rtt_us,
        current_bitrate_limit: user_bitrate_mbps.saturating_mul(1_000_000),
        available_decoders: available_decoders.to_vec(),
        hdr_active,
        // All Linux viewer decode and present paths (VA-API, Vulkan, NVDEC CUDA->Vulkan/RGB, CPU)
        // natively handle 8-bit NV12, so prefer 8-bit SDR with 10-bit fallback for older hosts.
        prefer_8bit_sdr: true,
    };
    let plan = compute_gaming_plan(&input);
    if plan.decoders.is_empty() {
        return None;
    }
    let (eff_w, eff_h) = plan.downscale_size.unwrap_or((width, height));
    let ceiling_bps = GamingModePolicy::target_bitrate_ceiling(eff_w, eff_h, refresh, rtt_us);
    let (display_msg, restore_display) = match plan.downscale_size {
        Some((dw, dh)) => {
            let gaming_display = Display {
                width: dw,
                height: dh,
                scale: 1.0,
                refresh: base_display.refresh,
                placement: base_display.placement,
                hdr: base_display.hdr,
                headroom: base_display.headroom,
            };
            (Some(gaming_display), Some(base_display))
        }
        None => (None, None),
    };
    let msg = Message::Configure {
        display: display_msg,
        bitrate: Some(plan.bitrate_limit),
        decoders: Some(plan.decoders),
        adapt: None,
        gaming: Some(plan.gaming_hint),
    };
    let snapshot = GamingSnapshot {
        restore_display,
        original_decoders,
        ceiling_bps,
        is_wan: GamingModePolicy::is_wan(rtt_us),
        active_bitrate_bps: plan.bitrate_limit,
        downscaled: plan.downscale_size,
    };
    Some((msg, snapshot))
}

/// Build the `Message::Configure` message that disables Gaming Mode 2.0 and restores the
/// pre-gaming display, bitrate cap (`0` = automatic), and decoder preference list.
pub fn build_gaming_restore(snapshot: GamingSnapshot, current_bitrate_mbps: u32) -> Message {
    Message::Configure {
        display: snapshot.restore_display,
        bitrate: Some(current_bitrate_mbps.saturating_mul(1_000_000)),
        decoders: Some(snapshot.original_decoders),
        adapt: None,
        gaming: Some(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_stand_in_and_swap_for_a_mac() {
        let plain = Input::default();
        assert_eq!(plain.map(0xE0, "macos"), 0xE0);
        assert_eq!(plain.map(0x39, "linux"), 0x39);
        let caps = Input { super_key: Stand::CapsLock, ctrl_key: Stand::RightAlt, ..Input::default() };
        assert_eq!(caps.map(0x39, "linux"), 0xE3);
        assert_eq!(caps.map(0xE6, "linux"), 0xE0);
        assert_eq!(caps.map(0x04, "linux"), 0x04);
        let mac = Input { ctrl_as_command: true, ..Input::default() };
        assert_eq!(mac.map(0xE0, "macOS"), 0xE3);
        assert_eq!(mac.map(0xE4, "macos"), 0xE7);
        assert_eq!(mac.map(0xE3, "macos"), 0xE0);
        assert_eq!(mac.map(0xE0, "linux"), 0xE0);
        // A stand-in for Ctrl is Command on a Mac too.
        let both = Input { ctrl_key: Stand::CapsLock, ctrl_as_command: true, ..Input::default() };
        assert_eq!(both.map(0x39, "macos"), 0xE3);
    }

    #[test]
    fn choices_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("remoteman-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = Store::load(&dir);
        assert_eq!((store.settings.media, store.settings.input), (Media::default(), Input::default()));
        store.settings.media = Media { sound: true, microphone: false, camera: false, clipboard: true };
        store.settings.input = Input { super_key: Stand::CapsLock, ctrl_key: Stand::RightCtrl, ctrl_as_command: true, scroll_reversed: true, draw_pointer: false, capture: true, touch: true, gamepad: false };
        store.save_settings();
        // A computer paired from here on starts with the defaults of that moment.
        store.used("desk:7791", "desk", "linux");
        store.update("desk:7791", |c| (c.media.camera, c.second_side, c.max_height) = (true, Side::Above, 1440));
        let again = Store::load(&dir);
        assert_eq!(again.settings.media, store.settings.media);
        assert_eq!(again.settings.input, store.settings.input);
        assert_eq!(again.find("desk:7791").unwrap().media, Media { sound: true, microphone: false, camera: true, clipboard: true });
        assert_eq!(again.find("desk:7791").unwrap().second_side, Side::Above);
        assert_eq!(again.find("desk:7791").unwrap().max_height, 1440);
        assert_eq!(fit_lines(3840, 2160, 1.25, 1440), (2560, 1440, 1.25 * 1440.0 / 2160.0));
        assert_eq!(fit_lines(1920, 1080, 1.0, 1440), (1920, 1080, 1.0));
        assert_eq!(fit_lines(3840, 2160, 2.0, 0), (3840, 2160, 2.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A computer saved before new ones followed the window ("picture-lines=0", chosen or not)
    /// follows the window now; the screen's own size chosen since stays chosen.
    #[test]
    fn an_old_computer_follows_the_window() {
        let dir = std::env::temp_dir().join(format!("remoteman-store-sizes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("viewer-computers");
        std::fs::write(&file, "[computer]\nname=old\naddress=old:7791\npicture-lines=0\n[computer]\nname=lines\naddress=lines:7791\npicture-lines=1080\n").unwrap();
        let mut store = Store::load(&dir);
        assert_eq!(store.find("old:7791").unwrap().max_height, WINDOW);
        assert_eq!(store.find("lines:7791").unwrap().max_height, 1080);
        store.update("lines:7791", |c| c.max_height = 0);
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("picture-lines=window") && saved.contains("picture-lines=screen"), "{saved}");
        let again = Store::load(&dir);
        assert_eq!((again.find("old:7791").unwrap().max_height, again.find("lines:7791").unwrap().max_height), (WINDOW, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quality_orders_and_saves_codecs() {
        let modes = vec![
            Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
            Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 },
            Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
        ];
        assert_eq!(Quality::Automatic.order(&modes), modes);
        let sharp = Quality::Sharp.order(&modes);
        assert_eq!((sharp[0].codec, sharp[0].chroma), (Codec::Hevc, Chroma::C444));
        let hevc = Quality::Hevc.order(&modes);
        assert_eq!((hevc[0].codec, hevc[0].chroma), (Codec::Hevc, Chroma::C420));
        assert_eq!(hevc.last().unwrap().chroma, Chroma::C444);
        let av1 = Quality::Av1.order(&modes);
        assert_eq!((av1[0].codec, av1[0].chroma), (Codec::Av1, Chroma::C420));
        assert_eq!(av1.last().unwrap().chroma, Chroma::C444);

        let dir = std::env::temp_dir().join(format!("remoteman-store-quality-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = Store::load(&dir);
        store.settings.quality = Quality::Hevc;
        store.save_settings();
        store.used("desk:7791", "desk", "linux");
        store.update("desk:7791", |c| c.quality = Quality::Av1);
        let again = Store::load(&dir);
        assert_eq!(again.settings.quality, Quality::Hevc);
        assert_eq!(again.find("desk:7791").unwrap().quality, Quality::Av1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gaming_mode_plan_clamps_caps_prefers_av1_8bit_sdr_and_restores_cleanly() {
        let decoders = vec![
            Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 },
            Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
            Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
        ];
        let sharp_order = Quality::Sharp.order(&decoders);
        let base_4k = Display {
            width: 3840,
            height: 2160,
            scale: 2.0,
            refresh: 60,
            placement: Placement::Extend,
            hdr: false,
            headroom: 0.0,
        };

        // WAN 4K60 SDR with unlimited bitrate: downscales to 1920x1080, 25 Mbps, AV1 4:2:0 8-bit first,
        // 10-bit fallback retained, 4:4:4 stripped, gaming: Some(true).
        let (enable, snap) = build_gaming_enable(base_4k, Some((3840, 2160, 60)), 25_000, 0, &decoders, sharp_order.clone(), false).unwrap();
        assert_eq!(snap.downscaled, Some((1920, 1080)));
        assert_eq!(snap.active_bitrate_bps, 25_000_000);
        assert_eq!(snap.ceiling_bps, 25_000_000);
        assert!(snap.is_wan);
        assert_eq!(snap.effective_bitrate_bps(300), 25_000_000);
        assert_eq!(snap.effective_bitrate_bps(0), 25_000_000);
        assert_eq!(snap.restore_display, Some(base_4k));
        match enable {
            Message::Configure { display, bitrate, decoders: decs, adapt, gaming } => {
                let d = display.expect("WAN 4K downscale display");
                assert_eq!((d.width, d.height, d.scale), (1920, 1080, 1.0));
                assert_eq!(bitrate, Some(25_000_000));
                assert_eq!(adapt, None);
                assert_eq!(gaming, Some(true));
                let decs = decs.expect("decoders");
                assert!(decs.iter().all(|m| m.chroma == Chroma::C420));
                assert_eq!(
                    decs,
                    vec![
                        Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 8 },
                        Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
                        Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 8 },
                        Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
                    ]
                );
            }
            other => panic!("expected Configure, got {other:?}"),
        }

        // Disable restores original 4K display, bitrate 0 (automatic), original Sharp order, gaming: Some(false).
        let restore = build_gaming_restore(snap, 0);
        assert_eq!(
            restore,
            Message::Configure {
                display: Some(base_4k),
                bitrate: Some(0),
                decoders: Some(sharp_order.clone()),
                adapt: None,
                gaming: Some(false),
            }
        );

        // LAN with lower 20 Mbps user cap: never raises cap, no downscale.
        let (lan_enable, lan_snap) = build_gaming_enable(base_4k, Some((3840, 2160, 120)), 2_000, 20, &decoders, sharp_order.clone(), false).unwrap();
        assert_eq!(lan_snap.downscaled, None);
        assert_eq!(lan_snap.ceiling_bps, 150_000_000);
        assert!(!lan_snap.is_wan);
        assert_eq!(lan_snap.effective_bitrate_bps(300), 300_000_000);
        assert_eq!(lan_snap.effective_bitrate_bps(0), 150_000_000);
        assert_eq!(lan_snap.active_bitrate_bps, 20_000_000);
        match lan_enable {
            Message::Configure { display, bitrate, gaming, .. } => {
                assert_eq!(display, None);
                assert_eq!(bitrate, Some(20_000_000));
                assert_eq!(gaming, Some(true));
            }
            other => panic!("expected Configure, got {other:?}"),
        }

        // LAN with explicit 300 Mbps user override: preserves 300 Mbps (not clamped to 150 Mbps).
        let (lan_override, lan_override_snap) = build_gaming_enable(base_4k, Some((3840, 2160, 120)), 2_000, 300, &decoders, sharp_order.clone(), false).unwrap();
        assert!(!lan_override_snap.is_wan);
        assert_eq!(lan_override_snap.ceiling_bps, 150_000_000);
        assert_eq!(lan_override_snap.active_bitrate_bps, 300_000_000);
        match lan_override {
            Message::Configure { display, bitrate, gaming, .. } => {
                assert_eq!(display, None);
                assert_eq!(bitrate, Some(300_000_000));
                assert_eq!(gaming, Some(true));
            }
            other => panic!("expected Configure, got {other:?}"),
        }

        // HDR active: keeps 10-bit 4:2:0 first (does NOT offer 8-bit ahead of 10-bit).
        let hdr_display = Display { hdr: true, headroom: 2.5, ..base_4k };
        let (hdr_enable, _) = build_gaming_enable(hdr_display, Some((1920, 1080, 120)), 20_000, 100, &decoders, sharp_order, true).unwrap();
        match hdr_enable {
            Message::Configure { bitrate, decoders: decs, .. } => {
                assert_eq!(bitrate, Some(35_000_000));
                assert_eq!(
                    decs.unwrap(),
                    vec![
                        Mode { codec: Codec::Av1, chroma: Chroma::C420, depth: 10 },
                        Mode { codec: Codec::Hevc, chroma: Chroma::C420, depth: 10 },
                    ]
                );
            }
            other => panic!("expected Configure, got {other:?}"),
        }

        // No 4:2:0 decoder available -> returns None cleanly.
        let only_444 = vec![Mode { codec: Codec::Hevc, chroma: Chroma::C444, depth: 10 }];
        assert!(build_gaming_enable(base_4k, Some((1920, 1080, 60)), 10_000, 0, &only_444, only_444.clone(), false).is_none());
    }
}
