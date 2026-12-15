//! One admission point per lead session, shared with its controlling devices.
//! Only the handler thread owns the worker and waits for it.

use super::{
    Button, Call, ClickSample, ClickSink, Connection, CursorMsg, Event, Gate, HostHandler, InputStamp, Message, State,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;

/// Optional input side of one accepted session. Calls run serially on their
/// own thread, concurrently with ordinary HostHandler callbacks. Configure
/// and Display are exclusive with input. The backend is dropped before left.
pub trait InputBackend: Send + 'static {
    fn input(&mut self, event: Event);
    fn click(&mut self, button: Button, _probe: bool) -> Option<ClickSample> {
        self.input(Event::Button { button, down: true });
        None
    }
    fn pointer_moved(&mut self) {}
    fn begin_input(&mut self, _stamp: InputStamp) {}
    fn end_input(&mut self) {}
}

// Keep the existing handler API and run exactly the same dispatch on both paths.
impl InputBackend for dyn HostHandler {
    fn input(&mut self, event: Event) {
        HostHandler::input(self, event)
    }
    fn click(&mut self, button: Button, probe: bool) -> Option<ClickSample> {
        HostHandler::click(self, button, probe)
    }
    fn pointer_moved(&mut self) {
        HostHandler::pointer_moved(self)
    }
    fn begin_input(&mut self, stamp: InputStamp) {
        HostHandler::begin_input(self, stamp)
    }
    fn end_input(&mut self) {
        HostHandler::end_input(self)
    }
}

pub(super) enum Delivery {
    Plain(Event),
    Motion(Event, u64, Arc<AtomicU64>),
    Click(Button, u64, Arc<ClickSink>),
}

pub(crate) struct Input {
    gate: Arc<Gate>,
    delivery: Delivery,
    stamp: Option<InputStamp>,
}

impl Input {
    pub(super) fn dequeued(&mut self) {
        if let (Some(s), Some(tick)) = (&mut self.stamp, self.gate.state.input_clock) {
            s.dequeued = tick();
        }
    }

    pub(super) fn deliver(self, handler: &mut (impl InputBackend + ?Sized)) {
        if !self.gate.live() || !self.gate.get().input {
            return;
        }
        let stamp = self.stamp;
        match self.delivery {
            Delivery::Plain(event) => {
                let moved = matches!(event, Event::PointerTo { .. } | Event::PointerBy { .. });
                with_input(handler, stamp, |h| h.input(event));
                if moved {
                    handler.pointer_moved();
                }
            }
            Delivery::Motion(event, id, progress) => {
                progress.store(u64::MAX, Ordering::SeqCst);
                with_input(handler, stamp, |h| h.input(event));
                progress.store(id, Ordering::SeqCst);
                handler.pointer_moved();
            }
            Delivery::Click(button, click, sink) => {
                let epoch = sink.epoch.load(Ordering::Acquire) as u16;
                let sample = with_input(handler, stamp, |h| h.click(button, sink.probe));
                if let Some(ClickSample { before, after: [x, y] }) = sample {
                    let motion = sink.motion.load(Ordering::SeqCst);
                    if motion < click
                        && (0.0..1.0).contains(&x)
                        && (0.0..1.0).contains(&y)
                        && let Some(tx) = sink.cursor.upgrade()
                    {
                        let before = before.filter(|_| sink.probe);
                        let _ = tx.send(CursorMsg::Message(Message::CursorClick { epoch, click, motion, x, y, before }));
                    }
                }
            }
        }
    }
}

fn with_input<H: InputBackend + ?Sized, T>(
    handler: &mut H,
    stamp: Option<InputStamp>,
    deliver: impl FnOnce(&mut H) -> T,
) -> T {
    let Some(stamp) = stamp else { return deliver(handler) };
    handler.begin_input(stamp);
    let result = deliver(handler);
    handler.end_input();
    result
}

// At most 256 records, including configuration fences. Even an all-text
// backlog is bounded (u16 byte count on the wire).
const CAPACITY: usize = 256;

pub(crate) enum Work {
    Input(Input),
    Fence(mpsc::Sender<()>, mpsc::Receiver<()>),
}

pub(crate) struct Fence {
    arrived: mpsc::Receiver<()>,
    resume: mpsc::Sender<()>,
}

impl Fence {
    pub(super) fn wait(self) -> mpsc::Sender<()> {
        let _ = self.arrived.recv();
        self.resume
    }
}

pub(super) struct Route {
    lead: Connection,
    worker: Option<mpsc::SyncSender<Work>>,
}

impl Route {
    fn enqueue(&self, tx: &mpsc::SyncSender<Work>, work: Work) -> bool {
        if let Err(e) = tx.try_send(work) {
            let reason: &[u8] = match e {
                mpsc::TrySendError::Full(_) => b"input queue full",
                mpsc::TrySendError::Disconnected(_) => b"input worker stopped",
            };
            self.lead.close(1u32.into(), reason);
            return false;
        }
        true
    }
}

pub(super) struct EndDevice<'a>(pub(super) &'a Gate);

impl Drop for EndDevice<'_> {
    fn drop(&mut self) {
        self.0.ended.store(true, Ordering::Release);
    }
}

impl Gate {
    fn live(&self) -> bool {
        !self.ended.load(Ordering::Acquire)
            && self.conn.close_reason().is_none()
            && self.lead.as_ref().is_none_or(|lead| lead.live())
    }

    fn belongs_to(&self, route: &Route) -> bool {
        let lead = self.lead.as_deref().unwrap_or(self);
        lead.conn.stable_id() == route.lead.stable_id()
    }

    pub(super) fn reader_failed(&self) {
        let slot = self.state.input.lock().unwrap();
        if let Some(route) = &*slot
            && route.worker.is_some()
            && self.belongs_to(route)
            && self.live()
        {
            self.conn.close(1u32.into(), b"input stream failed");
        }
    }

    pub(super) fn enqueue(
        self: &Arc<Self>,
        calls: &mpsc::Sender<Call>,
        delivery: Delivery,
        stamp: Option<InputStamp>,
    ) -> bool {
        let slot = self.state.input.lock().unwrap();
        let Some(route) = &*slot else { return false };
        // A cancelled reader can still be finishing a chunk, even after a
        // new lead with the same fingerprint has connected.
        if !self.belongs_to(route) || !self.live() {
            return false;
        }
        let input = Input { gate: self.clone(), delivery, stamp };
        match &route.worker {
            Some(tx) => route.enqueue(tx, Work::Input(input)),
            None => calls.send(Call::Input(input)).is_ok(),
        }
    }
}

impl State {
    // Publish both halves under the same lock as input admission. The handler
    // waits for all preceding input, then drops the resume sender after the
    // callback. No lock is held during either wait or any backend callback.
    pub(super) fn message(&self, calls: &mpsc::Sender<Call>, message: Message) {
        if !matches!(message, Message::Configure { .. } | Message::Display { .. }) {
            let _ = calls.send(Call::Message(message, None));
            return;
        }
        let slot = self.input.lock().unwrap();
        if let Some(route) = &*slot
            && let Some(tx) = &route.worker
        {
            let (ready, arrived) = mpsc::channel();
            let (resume, wait) = mpsc::channel();
            if route.enqueue(tx, Work::Fence(ready, wait)) {
                let _ = calls.send(Call::Message(message, Some(Fence { arrived, resume })));
            }
        } else {
            let _ = calls.send(Call::Message(message, None));
        }
    }
}

// Install the route atomically with Connected so even local tell_handler
// calls during setup are ordered. Readers only start after its reply.
pub(super) struct Session<'a>(&'a State);

impl<'a> Session<'a> {
    pub(super) fn open(
        state: &'a State,
        lead: &Connection,
        connect: impl FnOnce(mpsc::Receiver<Work>) -> bool,
    ) -> Option<Self> {
        let mut slot = state.input.lock().unwrap();
        let (tx, rx) = mpsc::sync_channel(CAPACITY);
        if !connect(rx) {
            return None;
        }
        *slot = Some(Route { lead: lead.clone(), worker: Some(tx) });
        Some(Self(state))
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        self.0.input.lock().unwrap().take();
    }
}

pub(super) struct Worker {
    thread: Option<thread::JoinHandle<()>>,
    state: Arc<State>,
    lead: Connection,
}

impl Worker {
    pub(super) fn start(
        state: &Arc<State>,
        backend: Option<Box<dyn InputBackend>>,
        rx: mpsc::Receiver<Work>,
    ) -> std::io::Result<Option<Self>> {
        let (lead, mut backend) = {
            let mut slot = state.input.lock().unwrap();
            let Some(route) = slot.as_mut() else { return Ok(None) };
            let Some(backend) = backend else {
                route.worker = None;
                return Ok(None);
            };
            (route.lead.clone(), backend)
        };
        let conn = lead.clone();
        let thread = thread::Builder::new().name("remoteman input".into()).spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                while let Ok(work) = rx.recv() {
                    match work {
                        Work::Input(mut input) => {
                            input.dequeued();
                            input.deliver(&mut *backend);
                        }
                        Work::Fence(ready, wait) => {
                            let _ = ready.send(());
                            let _ = wait.recv();
                        }
                    }
                }
            }));
            if outcome.is_err() {
                conn.close(1u32.into(), b"input worker failed");
            }
        })?;
        Ok(Some(Self { thread: Some(thread), state: state.clone(), lead }))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // On unwind the session may still be open. Never disconnect a
        // replacement whose Connected is already waiting in the host FIFO.
        {
            let mut slot = self.state.input.lock().unwrap();
            if slot.as_ref().is_some_and(|r| r.lead.stable_id() == self.lead.stable_id()) {
                slot.take();
                self.lead.close(1u32.into(), b"host handler stopped");
            }
        }
        let _ = self.thread.take().unwrap().join();
    }
}
