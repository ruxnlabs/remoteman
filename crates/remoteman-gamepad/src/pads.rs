//! The thread that reads this device's controllers and sends what the [`Tracker`] says, and the
//! handle a viewer holds on it.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::{Event, State, Tracker};

/// No pad's state goes more often than this (250 times a second: what the Windows viewer has
/// always read XInput at, and no more than a controller reports).
pub(crate) const POLL: Duration = Duration::from_millis(4);

/// What a source has seen. The number tells its controllers apart.
pub(crate) enum Change {
    Found(u32, String),
    Gone(u32),
    State(u32, State),
}

/// This system's controllers.
pub(crate) trait Source: Send + 'static {
    /// What has happened since the last call, waiting for something if nothing has: no longer
    /// than `until`, which is when the tracker next has something to send (`None`: not until a
    /// controller changes). `active`: the controllers are some computer's now.
    fn wait(&mut self, active: bool, until: Option<Duration>) -> Vec<Change>;

    /// What ends a wait early from another thread, where unparking the thread doesn't.
    fn waker(&self) -> Option<Box<dyn Fn() + Send + Sync>> {
        None
    }

    /// Drive controller `key`'s rumble motors (`large` low-frequency, `small` high-frequency, 0..=255).
    fn rumble(&mut self, _key: u32, _large: u8, _small: u8) {}
}

struct Inner<T> {
    tracker: Tracker<u32>,
    /// Where the controllers' states go, or went until the window lost the keyboard.
    to: Option<Weak<T>>,
    /// They go there now.
    active: bool,
}

struct Shared<T> {
    inner: Mutex<Inner<T>>,
    rumbles: Mutex<BTreeMap<u8, (u8, u8)>>,
    send: fn(&T, Event),
    quit: AtomicBool,
}

/// This device's game controllers, read on a thread of their own from when this is made, and
/// sent to a session's connection (`T`) while the viewer says they are its.
pub struct Pads<T> {
    shared: Arc<Shared<T>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl<T: Send + Sync + 'static> Pads<T> {
    /// Start watching. `send` puts an event on a connection (it must not block); `say` is given
    /// a line for the log when a controller is found or goes.
    #[cfg(any(target_os = "linux", windows))]
    pub fn start(send: fn(&T, Event), say: impl Fn(&str) + Send + 'static) -> Self {
        #[cfg(target_os = "linux")]
        let source = crate::linux::Evdev::open();
        #[cfg(windows)]
        let source: Result<_, String> = Ok(crate::xinput::XInput::default());
        match source {
            Ok(source) => Self::start_with(source, send, say),
            Err(e) => {
                say(&format!("game controllers can't be read here: {e}"));
                Self { shared: Arc::new(Shared::new(send)), wake: Box::new(|| {}) }
            }
        }
    }

    pub(crate) fn start_with(source: impl Source, send: fn(&T, Event), say: impl Fn(&str) + Send + 'static) -> Self {
        let shared = Arc::new(Shared::new(send));
        let waker = source.waker();
        let s = shared.clone();
        let thread = std::thread::Builder::new().name("controllers".into()).spawn(move || run(&s, source, say)).ok();
        let wake = move || {
            if let Some(w) = &waker {
                w();
            }
            if let Some(t) = &thread {
                t.thread().unpark();
            }
        };
        Self { shared, wake: Box::new(wake) }
    }

    /// Where the controllers go now; called as often as the viewer likes (every tick).
    ///
    /// `Some`: they are this connection's, because its session is the one in front, its computer
    /// lists `gamepad` and the setting is on. Each controller's state goes to it at once.
    /// `None`: they are nobody's (the window lost the keyboard, a dialog is up): what was held
    /// is let go, and nothing more goes. Only a weak reference to the connection is kept.
    pub fn update(&self, to: Option<&Arc<T>>) {
        // Declared before the lock so that it is let go after it.
        let was;
        let mut inner = self.shared.inner.lock().unwrap();
        was = inner.to.as_ref().and_then(Weak::upgrade);
        let now = Instant::now();
        match to {
            Some(to) => {
                let same = was.as_ref().is_some_and(|w| Arc::ptr_eq(w, to));
                if same && inner.active {
                    return;
                }
                if !same {
                    for (pad, _) in inner.tracker.plugged() {
                        self.shared.rumbles.lock().unwrap().insert(pad, (0, 0));
                    }
                    inner.tracker.forget();
                    inner.to = Some(Arc::downgrade(to));
                }
                inner.active = true;
                for event in inner.tracker.due(now) {
                    (self.shared.send)(to, event);
                }
            }
            None => {
                if !inner.active {
                    return;
                }
                inner.active = false;
                for (pad, _) in inner.tracker.plugged() {
                    self.shared.rumbles.lock().unwrap().insert(pad, (0, 0));
                }
                let events = inner.tracker.rest(now);
                if let Some(was) = &was {
                    for event in events {
                        (self.shared.send)(was, event);
                    }
                }
            }
        }
        drop(inner);
        (self.wake)();
    }

    /// Drive virtual/physical controller `pad`'s vibration motors while the session is active.
    pub fn rumble(&self, pad: u8, large: u8, small: u8) {
        if !self.shared.inner.lock().unwrap().active {
            return;
        }
        self.shared.rumbles.lock().unwrap().insert(pad, (large, small));
        (self.wake)();
    }

    /// The session ends: every pad its computer knew of is sent as gone. Call it while the
    /// connection is still there.
    pub fn leave(&self) {
        let was;
        let mut inner = self.shared.inner.lock().unwrap();
        was = inner.to.take().and_then(|w| w.upgrade());
        inner.active = false;
        for (pad, _) in inner.tracker.plugged() {
            self.shared.rumbles.lock().unwrap().insert(pad, (0, 0));
        }
        let events = inner.tracker.leave();
        if let Some(was) = &was {
            for event in events {
                (self.shared.send)(was, event);
            }
        }
        drop(inner);
        (self.wake)();
    }
}

impl<T> Drop for Pads<T> {
    fn drop(&mut self) {
        self.shared.quit.store(true, Ordering::Relaxed);
        (self.wake)();
    }
}

impl<T> Shared<T> {
    fn new(send: fn(&T, Event)) -> Self {
        Self { inner: Mutex::new(Inner { tracker: Tracker::default(), to: None, active: false }), rumbles: Mutex::new(BTreeMap::new()), send, quit: AtomicBool::new(false) }
    }
}

fn drain_rumbles<T>(shared: &Shared<T>, source: &mut impl Source) {
    let pending: Vec<(u8, (u8, u8))> = std::mem::take(&mut *shared.rumbles.lock().unwrap()).into_iter().collect();
    if pending.is_empty() {
        return;
    }
    let mapped: Vec<(u32, u8, u8)> = {
        let inner = shared.inner.lock().unwrap();
        pending.into_iter().filter_map(|(pad, (large, small))| inner.tracker.key(pad).map(|key| (key, large, small))).collect()
    };
    for (key, large, small) in mapped {
        source.rumble(key, large, small);
    }
}

fn run<T>(shared: &Shared<T>, mut source: impl Source, say: impl Fn(&str)) {
    let mut names: HashMap<u32, String> = HashMap::new();
    // No state goes before this: `POLL` after the last ones went.
    let mut next = Instant::now();
    while !shared.quit.load(Ordering::Relaxed) {
        drain_rumbles(shared, &mut source);
        let (active, until) = {
            let mut inner = shared.inner.lock().unwrap();
            // A connection that went without a word (its session was dropped): nobody's.
            if inner.active && inner.to.as_ref().is_none_or(|w| w.strong_count() == 0) {
                inner.active = false;
                inner.to = None;
                for (pad, _) in inner.tracker.plugged() {
                    shared.rumbles.lock().unwrap().insert(pad, (0, 0));
                }
                inner.tracker.forget();
            }
            let now = Instant::now();
            let until = if inner.active { inner.tracker.wait(now).map(|w| w.max(next.saturating_duration_since(now))) } else { None };
            (inner.active, until)
        };
        let changes = source.wait(active, until);
        // Declared before the lock so that it is let go after it.
        let to;
        let mut inner = shared.inner.lock().unwrap();
        to = inner.to.as_ref().and_then(Weak::upgrade);
        for change in changes {
            match change {
                Change::Found(key, name) => {
                    match inner.tracker.plug(key) {
                        Some(pad) => say(&format!("controller found: {name} (pad {pad})")),
                        None => say(&format!("controller found: {name} (not used: four are already)")),
                    }
                    names.insert(key, name);
                }
                Change::Gone(key) => {
                    say(&format!("controller gone: {}", names.remove(&key).unwrap_or_default()));
                    // The computer hears of it even while the controllers rest: it still shows the pad.
                    if let (Some((_, Some(gone))), Some(to)) = (inner.tracker.unplug(key), &to) {
                        (shared.send)(to, gone);
                    }
                }
                Change::State(key, state) => inner.tracker.set(key, state),
            }
        }
        let now = Instant::now();
        if let (true, Some(to)) = (inner.active && now >= next, &to) {
            let events = inner.tracker.due(now);
            if !events.is_empty() {
                next = now + POLL;
            }
            for event in events {
                (shared.send)(to, event);
            }
        }
        drop(inner);
        drop(to);
        drain_rumbles(shared, &mut source);
    }
    let active: Vec<u32> = shared.inner.lock().unwrap().tracker.plugged().into_iter().map(|(_, k)| k).collect();
    for key in active {
        source.rumble(key, 0, 0);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::{button, gone};

    /// A source that sees what the test says it sees.
    struct Scripted(mpsc::Receiver<Change>, mpsc::Sender<(u32, u8, u8)>);

    impl Source for Scripted {
        fn wait(&mut self, _active: bool, until: Option<Duration>) -> Vec<Change> {
            // Short waits, so that a test's `update` is noticed without a waker.
            let first = self.0.recv_timeout(until.unwrap_or(Duration::from_millis(5)).min(Duration::from_millis(5)));
            first.into_iter().chain(self.0.try_iter()).collect()
        }

        fn rumble(&mut self, key: u32, large: u8, small: u8) {
            let _ = self.1.send((key, large, small));
        }
    }

    type Sent = Mutex<Vec<Event>>;

    fn pads() -> (Pads<Sent>, mpsc::Sender<Change>, mpsc::Receiver<String>, mpsc::Receiver<(u32, u8, u8)>) {
        let (changes, source) = mpsc::channel();
        let (lines, said) = mpsc::channel();
        let (rtx, rrx) = mpsc::channel();
        let pads = Pads::start_with(Scripted(source, rtx), |to: &Sent, e| to.lock().unwrap().push(e), move |line| drop(lines.send(line.to_owned())));
        (pads, changes, said, rrx)
    }

    /// What has been sent, once it is `n` events long (or as it is after two seconds).
    fn sent(to: &Sent, n: usize) -> Vec<Event> {
        let until = Instant::now() + Duration::from_secs(2);
        while to.lock().unwrap().len() < n && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        to.lock().unwrap().clone()
    }

    /// Wait until `event` has been sent (two seconds at most).
    fn wait_for(to: &Sent, event: &Event) {
        let until = Instant::now() + Duration::from_secs(2);
        while !to.lock().unwrap().contains(event) {
            assert!(Instant::now() < until, "{event:?} was never sent: {:?}", to.lock().unwrap());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn pressed(buttons: u16) -> State {
        State { buttons, ..State::default() }
    }

    #[test]
    fn controllers_go_to_the_session_while_they_are_its_and_are_gone_when_it_ends() {
        let (pads, changes, said, rumbles) = pads();
        let host = Arc::new(Sent::default());
        // Found before any session: said, sent nowhere.
        changes.send(Change::Found(21, "a pad".into())).unwrap();
        changes.send(Change::State(21, pressed(button::A))).unwrap();
        assert_eq!(said.recv_timeout(Duration::from_secs(2)).unwrap(), "controller found: a pad (pad 0)");
        std::thread::sleep(Duration::from_millis(50));
        // The session takes them: the pad as it is now, at once.
        pads.update(Some(&host));
        assert_eq!(sent(&host, 1), [pressed(button::A).event(0)]);
        // Rumble routes to the active pad's key, and stops when the session rests.
        pads.rumble(0, 200, 80);
        assert_eq!(rumbles.recv_timeout(Duration::from_secs(2)).unwrap(), (21, 200, 80));
        // A change, from the thread.
        changes.send(Change::State(21, pressed(button::A | button::B))).unwrap();
        assert_eq!(sent(&host, 2)[1], pressed(button::A | button::B).event(0));
        // Held: said again within a little over 100 ms.
        let began = Instant::now();
        assert_eq!(sent(&host, 3)[2], pressed(button::A | button::B).event(0));
        assert!(began.elapsed() < Duration::from_millis(400));
        // The window loses the keyboard: let go there, and no more repeats.
        pads.update(None);
        assert_eq!(rumbles.recv_timeout(Duration::from_secs(2)).unwrap(), (21, 0, 0));
        let n = host.lock().unwrap().len();
        assert_eq!(host.lock().unwrap()[n - 1], State::default().event(0));
        changes.send(Change::State(21, pressed(button::X))).unwrap();
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(host.lock().unwrap().len(), n);
        // It has it again: the pad as it is now.
        pads.update(Some(&host));
        assert_eq!(sent(&host, n + 1)[n], pressed(button::X).event(0));
        // A second controller is the next pad; unplugged, it is gone.
        changes.send(Change::Found(22, "another".into())).unwrap();
        wait_for(&host, &State::default().event(1));
        changes.send(Change::Gone(22)).unwrap();
        wait_for(&host, &gone(1));
        assert_eq!(host.lock().unwrap().last(), Some(&gone(1)));
        assert_eq!(said.recv_timeout(Duration::from_secs(2)).unwrap(), "controller found: another (pad 1)");
        assert_eq!(said.recv_timeout(Duration::from_secs(2)).unwrap(), "controller gone: another");
        // The session ends: the pad that is left is gone, and that is the last word.
        pads.leave();
        let all = host.lock().unwrap().clone();
        assert_eq!(all.last(), Some(&gone(0)));
        changes.send(Change::State(21, pressed(button::Y))).unwrap();
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(host.lock().unwrap().len(), all.len());
    }

    #[test]
    fn another_session_hears_of_every_controller_and_a_dropped_one_of_nothing() {
        let (pads, changes, _said, _rumbles) = pads();
        let first = Arc::new(Sent::default());
        changes.send(Change::Found(1, "a pad".into())).unwrap();
        pads.update(Some(&first));
        assert_eq!(sent(&first, 1), [State::default().event(0)]);
        // The session is dropped without a word; the thread must not hold it.
        let weak = Arc::downgrade(&first);
        drop(first);
        changes.send(Change::State(1, pressed(button::A))).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(weak.strong_count(), 0);
        // The next one is told of the pad as it is.
        let second = Arc::new(Sent::default());
        pads.update(Some(&second));
        assert_eq!(sent(&second, 1), [pressed(button::A).event(0)]);
    }
}
