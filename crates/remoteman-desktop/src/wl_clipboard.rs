//! The clipboard on wlroots-style compositors, through `ext-data-control-v1` (Hyprland 0.57,
//! wlroots 0.19): what `clipboard.rs` does through Mutter or the portal, in the same shape. A
//! thread of its own holds the Wayland connection; the clipboard's calls become requests on it,
//! and what the compositor says comes back as the same signals Mutter sends:
//! - a `selection` (the clipboard's new content, or none) is an owner change, with its types;
//! - a `send` on our own offer (an app pasting it) is a transfer, its pipe kept by number until
//!   [`WlClip::take_pipe`] collects it.
//!
//! What the compositor does, as read in the protocol and seen on Hyprland 0.57.2: our own offer
//! is announced back to us as a selection like any other, so the first selection after we set
//! one is taken as ours.

use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::{Context, Result, bail};
use tokio::sync::mpsc as amp;
use wayland_client::backend::ObjectId;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop, event_created_child};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_device_v1::{self, ExtDataControlDeviceV1};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1;
use wayland_protocols::ext::data_control::v1::client::ext_data_control_offer_v1::{self, ExtDataControlOfferV1};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_source_v1::{self, ExtDataControlSourceV1};

/// What the clipboard thread reports, as `clipboard.rs` takes it.
pub(crate) enum Note {
    /// The clipboard's content changed: its types (none: empty), and whether it is our offer.
    Owner { types: Vec<String>, ours: bool },
    /// An app pastes our offer as this type; its pipe is kept under this number.
    Transfer(String, u32),
    /// The compositor ended the clipboard.
    Closed,
}

enum Cmd {
    Set(Vec<String>),
    Clear,
    Read(String, OwnedFd),
}

/// The clipboard thread, from the outside.
pub(crate) struct WlClip {
    tx: mpsc::Sender<Cmd>,
    /// Written to wake the thread when a command is waiting.
    wake: OwnedFd,
    notes: Mutex<Option<amp::UnboundedReceiver<Note>>>,
    pipes: Arc<Mutex<HashMap<u32, OwnedFd>>>,
}

impl WlClip {
    /// Start the thread on a connection of its own to this session's compositor.
    pub(crate) fn start() -> Result<Arc<Self>> {
        let conn = Connection::connect_to_env().context("connect to the Wayland compositor")?;
        let (globals, mut queue) = registry_queue_init::<St>(&conn).context("the compositor's globals")?;
        let qh = queue.handle();
        let seat: WlSeat = globals.bind(&qh, 1..=1, ()).context("the compositor offers no seat")?;
        let manager: ExtDataControlManagerV1 = globals.bind(&qh, 1..=1, ()).context("the compositor offers no ext-data-control (clipboard)")?;
        let device = manager.get_data_device(&seat, &qh, ());
        let (notes_tx, notes_rx) = amp::unbounded_channel();
        let pipes = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = mpsc::channel();
        let (wake_r, wake_w) = pipe()?;
        let mut st = St { notes: notes_tx, pipes: pipes.clone(), offers: HashMap::new(), current: None, source: None, expect_own: false, serial: 0, manager, device };
        queue.roundtrip(&mut st).context("the clipboard")?;
        std::thread::Builder::new().name("clipboard".into()).spawn(move || {
            if let Err(e) = run(conn, queue, st, rx, wake_r, qh) {
                tracing::warn!("the clipboard ended: {e:#}");
            }
        })?;
        Ok(Arc::new(Self { tx, wake: wake_w, notes: Mutex::new(Some(notes_rx)), pipes }))
    }

    fn send(&self, cmd: Cmd) -> Result<()> {
        self.tx.send(cmd).ok().context("the clipboard has ended")?;
        // SAFETY: one byte from a valid buffer into our own pipe.
        unsafe { libc::write(self.wake.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
        Ok(())
    }

    /// Offer these types as the clipboard's content.
    pub(crate) fn set(&self, types: Vec<String>) -> Result<()> {
        self.send(Cmd::Set(types))
    }

    /// Take our offer off the clipboard.
    pub(crate) fn clear(&self) -> Result<()> {
        self.send(Cmd::Clear)
    }

    /// The clipboard's content as `mime`, through the pipe whose reading end this returns.
    pub(crate) fn read(&self, mime: &str) -> Result<OwnedFd> {
        let (r, w) = pipe()?;
        self.send(Cmd::Read(mime.to_owned(), w))?;
        Ok(r)
    }

    /// The pipe for a transfer, once.
    pub(crate) fn take_pipe(&self, serial: u32) -> Option<OwnedFd> {
        self.pipes.lock().unwrap().remove(&serial)
    }

    /// What the thread reports, once.
    pub(crate) fn notes(&self) -> Option<amp::UnboundedReceiver<Note>> {
        self.notes.lock().unwrap().take()
    }
}

impl Drop for WlClip {
    fn drop(&mut self) {
        // Ends the thread: the command channel closes, and the wake tells it to look.
        // SAFETY: as in `send`.
        unsafe { libc::write(self.wake.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
    }
}

fn pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: two ints for the new pipe's ends. O_NONBLOCK is required for tokio::net::unix::pipe.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        bail!("pipe: {}", std::io::Error::last_os_error());
    }
    // SAFETY: both just made, and ours.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

struct St {
    notes: amp::UnboundedSender<Note>,
    pipes: Arc<Mutex<HashMap<u32, OwnedFd>>>,
    /// Offers the compositor has introduced, with the types each has said so far.
    offers: HashMap<ObjectId, (ExtDataControlOfferV1, Vec<String>)>,
    /// What the clipboard holds now, when it isn't ours.
    current: Option<ExtDataControlOfferV1>,
    source: Option<ExtDataControlSourceV1>,
    /// We set the clipboard and haven't heard it back yet.
    expect_own: bool,
    serial: u32,
    manager: ExtDataControlManagerV1,
    device: ExtDataControlDeviceV1,
}

fn run(conn: Connection, mut queue: wayland_client::EventQueue<St>, mut st: St, rx: mpsc::Receiver<Cmd>, wake: OwnedFd, qh: QueueHandle<St>) -> Result<()> {
    loop {
        queue.dispatch_pending(&mut st)?;
        conn.flush()?;
        let Some(read) = queue.prepare_read() else { continue };
        let mut fds = [libc::pollfd { fd: read.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        // SAFETY: two valid pollfds.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            bail!("poll: {e}");
        }
        if fds[0].revents != 0 {
            read.read()?;
        } else {
            drop(read);
        }
        if fds[1].revents != 0 {
            let mut buf = [0u8; 64];
            // SAFETY: into our own buffer.
            unsafe { libc::read(wake.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            loop {
                match rx.try_recv() {
                    Ok(cmd) => st.command(cmd, &qh),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if st.source.is_some() {
                            st.device.set_selection(None);
                        }
                        st.device.destroy();
                        let _ = conn.flush();
                        return Ok(());
                    }
                }
            }
        }
    }
}

impl St {
    fn command(&mut self, cmd: Cmd, qh: &QueueHandle<St>) {
        match cmd {
            Cmd::Set(types) => {
                let source = self.manager.create_data_source(qh, ());
                for t in &types {
                    source.offer(t.clone());
                }
                self.device.set_selection(Some(&source));
                if let Some(old) = self.source.replace(source) {
                    old.destroy();
                }
                self.expect_own = true;
            }
            Cmd::Clear => {
                if let Some(old) = self.source.take() {
                    self.device.set_selection(None);
                    old.destroy();
                }
            }
            Cmd::Read(mime, to) => {
                if let Some(offer) = &self.current {
                    offer.receive(mime, to.as_fd());
                }
                // Our end goes, so the app's closing it is the end of the content.
                drop(to);
            }
        }
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for St {
    fn event(st: &mut Self, _: &ExtDataControlDeviceV1, event: ext_data_control_device_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use ext_data_control_device_v1::Event as E;
        match event {
            E::DataOffer { id } => {
                st.offers.insert(id.id(), (id, Vec::new()));
            }
            E::Selection { id } => {
                let (types, offer) = match id.and_then(|o| st.offers.remove(&o.id())) {
                    Some((offer, types)) => (types, Some(offer)),
                    None => (Vec::new(), None),
                };
                if let Some(old) = std::mem::replace(&mut st.current, offer) {
                    old.destroy();
                }
                let ours = std::mem::take(&mut st.expect_own) && st.source.is_some();
                if ours {
                    // Not ours to read back.
                    if let Some(o) = st.current.take() {
                        o.destroy();
                    }
                }
                let _ = st.notes.send(Note::Owner { types, ours });
            }
            // The primary selection (middle-click paste) isn't shared; its offers go.
            E::PrimarySelection { id } => {
                if let Some((o, _)) = id.and_then(|o| st.offers.remove(&o.id())) {
                    o.destroy();
                }
            }
            E::Finished => {
                let _ = st.notes.send(Note::Closed);
            }
            _ => {}
        }
    }

    event_created_child!(St, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for St {
    fn event(st: &mut Self, offer: &ExtDataControlOfferV1, event: ext_data_control_offer_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event
            && let Some((_, types)) = st.offers.get_mut(&offer.id())
        {
            types.push(mime_type);
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, ()> for St {
    fn event(st: &mut Self, source: &ExtDataControlSourceV1, event: ext_data_control_source_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use ext_data_control_source_v1::Event as E;
        match event {
            E::Send { mime_type, fd } => {
                st.serial = st.serial.wrapping_add(1);
                st.pipes.lock().unwrap().insert(st.serial, fd);
                let _ = st.notes.send(Note::Transfer(mime_type, st.serial));
            }
            E::Cancelled => {
                source.destroy();
                if st.source.as_ref() == Some(source) {
                    st.source = None;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for St {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

delegate_noop!(St: ignore WlSeat);
delegate_noop!(St: ignore ExtDataControlManagerV1);
