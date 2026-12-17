//! Opt-in desktop routing and the separate, locally armed HID lab.
//! A writer belongs to one connection. Shutdown closes that writer even if the
//! last I/O was ambiguous. Never replay a possibly accepted edge via SendInput.

#[cfg(windows)]
use remoteman_core::{Button, Event, TouchPhase};
#[cfg(not(windows))]
use remoteman_proto::input::{Button, Event, TouchPhase};
use std::time::{Duration, Instant};

#[cfg(windows)]
use crate::input::coordinates;
#[cfg(not(windows))]
#[path = "input/coordinates.rs"]
mod coordinates;

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
mod desktop;
#[cfg(all(windows, target_arch = "x86_64"))]
mod device;
#[cfg(all(windows, target_arch = "x86_64"))]
mod guard;
#[cfg(any(test, all(windows, target_arch = "x86_64")))]
mod regular;
#[cfg(any(windows, test))]
pub(crate) mod status;

type Pixel = (i32, i32);
type Report = [u8; 9];
type NkroReport = [u8; 21];

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
struct Screen(u32, u32);

impl Screen {
    fn supported(self) -> bool {
        (1..=16384).contains(&self.0) && (1..=16384).contains(&self.1)
    }

    fn point(self, x: f32, y: f32) -> Option<Pixel> {
        if !self.supported() || !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
            return None;
        }
        Some((coordinates::pixel(x, self.0), coordinates::pixel(y, self.1)))
    }

    fn absolute(self, (x, y): Pixel, buttons: u8) -> Report {
        // Use the same cell centre as the standalone comparison and SendInput.
        let code = |p, n| ((coordinates::absolute(p, 0, n as i32) / 2) as u16).to_le_bytes();
        let [xl, xh] = code(x, self.0);
        let [yl, yh] = code(y, self.1);
        [1, buttons, xl, xh, yl, yh, 0, 0, 0]
    }
}

#[derive(Default, Copy, Clone, Eq, PartialEq)]
struct Held {
    buttons: u8,
    mods: u8,
    keys: [u8; 6],
}

impl Held {
    fn any(self) -> bool {
        self.buttons != 0 || self.mods != 0 || self.keys != [0; 6]
    }

    fn button(&mut self, button: Button, down: bool) -> bool {
        let mask = 1 << (button as u8);
        if (self.buttons & mask != 0) == down {
            return false;
        }
        self.buttons ^= mask;
        true
    }

    fn keyboard(&mut self, usage: u16, down: bool) -> Option<Report> {
        // Only the subset described by protocol.h is representable. Never
        // evict a held key on overflow and never truncate a 16-bit usage.
        let key = u8::try_from(usage).ok()?;
        match key {
            0xe0..=0xe7 => {
                let mask = 1 << (key - 0xe0);
                if (self.mods & mask != 0) == down {
                    return None;
                }
                self.mods ^= mask;
            }
            0x04..=0x65 | 0x68..=0x73 | 0x7f..=0x81 | 0x87..=0x8b => {
                if down {
                    if self.keys.contains(&key) {
                        return None;
                    }
                    *self.keys.iter_mut().find(|k| **k == 0)? = key;
                } else {
                    *self.keys.iter_mut().find(|k| **k == key)? = 0;
                }
            }
            _ => return None,
        }
        let mut report = [2, self.mods, 0, 0, 0, 0, 0, 0, 0];
        report[3..].copy_from_slice(&self.keys);
        Some(report)
    }
}

trait Port {
    fn write(&mut self, report: Report) -> bool;
    fn write_nkro(&mut self, _report: NkroReport) -> bool {
        false
    }
    fn heartbeat(&mut self) -> bool;
}

trait Target {
    fn valid(&self, point: Option<Pixel>) -> bool;
    fn cursor(&self) -> Option<Pixel>;
}

struct Writer<P, T> {
    port: P,
    target: T,
    screen: Screen,
    held: Held,
    last: Instant,
    scroll: f64,
    positioned: Option<Pixel>,
}

// An idle writer is allowed. A failed or revoked writer remains closed for
// the rest of the connection, including across video restarts.
enum Session<P, T> {
    Waiting(P),
    Active(Writer<P, T>),
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Delivery {
    Accepted,
    Skipped,
    Refused,
    Abort,
}

impl<P: Port, T: Target> Writer<P, T> {
    fn deliver(&mut self, event: &Event, now: Instant) -> Delivery {
        use Delivery::*;
        let mut next = self.held;
        let mut point = None;
        let report = match *event {
            Event::PointerTo { x, y } | Event::ButtonAt { x, y, .. } => {
                let Some(pixel) = self.screen.point(x, y) else {
                    return Abort;
                };
                if let Event::ButtonAt { button, down, .. } = *event {
                    if !next.button(button, down) {
                        return Refused;
                    }
                }
                point = Some(pixel);
                self.screen.absolute(pixel, next.buttons)
            }
            Event::Button { button, down } => {
                if !next.button(button, down) {
                    return Skipped;
                }
                // Validate the actual pointer before a positionless press.
                // A release has no coordinate fields even after a local warp.
                if down {
                    let Some(cursor) = self.target.cursor() else {
                        return Abort;
                    };
                    // A legacy pair must refer to a move actually accepted
                    // during this grant, never a pre-grant or stale target.
                    if self.positioned != Some(cursor) {
                        return Abort;
                    }
                    point = Some(cursor);
                }
                [3, next.buttons, 0, 0, 0, 0, 0, 0, 0]
            }
            Event::Key { usage, down } => {
                // Restrict the supervised trial to letters, number-row keys
                // and Shift. System shortcuts and media keys are global.
                if !matches!(usage, 0x04..=0x27 | 0xe1 | 0xe5) {
                    return if down { Abort } else { Skipped };
                }
                let Some(report) = next.keyboard(usage, down) else {
                    return Skipped;
                };
                report
            }
            Event::Scroll { dx, dy } => {
                if dx != 0.0 || !dy.is_finite() {
                    return Refused;
                }
                // The lab descriptor has an integral vertical wheel. Keep
                // fractional detents and never warp back to a cached position.
                let pixels = self.scroll - f64::from(dy);
                let turns = (pixels / 50.0).trunc();
                if !(-127.0..=127.0).contains(&turns) {
                    return Refused;
                }
                self.scroll = pixels - turns * 50.0;
                if turns == 0.0 {
                    return Skipped;
                }
                [3, next.buttons, 0, 0, 0, 0, turns as i8 as u8, 0, 0]
            }
            Event::Display(0) => return Skipped,
            Event::Display(_) | Event::PointerBy { .. } => return Abort,
            _ => return Refused,
        };
        if !self.target.valid(point) || !self.port.write(report) {
            return Abort;
        }
        self.held = next;
        if report[0] == 1 {
            self.positioned = point;
        }
        self.last = now;
        Accepted
    }

    fn maintain(&mut self, live: bool, now: Instant) -> bool {
        if !self.target.valid(None) {
            return false;
        }
        if !self.held.any() {
            return true;
        }
        if !live {
            return false;
        }
        let age = now.saturating_duration_since(self.last);
        if age >= Duration::from_secs(2) {
            return false;
        }
        if age >= Duration::from_millis(500) {
            if !self.port.heartbeat() {
                return false;
            }
            self.last = now;
        }
        true
    }
}

// The first valid foreground lease may arrive after the video connection.
// Once lost, it cannot be inherited by a new window or another connection.
impl<P: Port, T: Target> Session<P, T> {
    fn arm(
        &mut self,
        screen: Screen,
        held: bool,
        acquire: impl FnOnce() -> Option<T>,
        now: Instant,
    ) {
        if held || !matches!(self, Self::Waiting(_)) || !screen.supported() {
            return;
        }
        let Some(target) = acquire() else { return };
        if !target.valid(None) {
            return;
        }
        let Self::Waiting(port) = std::mem::replace(self, Self::Closed) else {
            unreachable!()
        };
        *self = Self::Active(Writer {
            port,
            target,
            screen,
            held: Held::default(),
            last: now,
            scroll: 0.0,
            positioned: None,
        });
    }

    fn queued(
        &mut self,
        event: &Event,
        screen: Screen,
        now: Instant,
        received: Option<i64>,
        granted: i64,
    ) -> Delivery {
        // A report may wait in the worker FIFO across the local claim.
        // Never replay it afterwards or continue a partially dropped chord.
        if matches!(self, Self::Active(_))
            && !matches!(event, Event::Display(_))
            && (granted <= 0 || !received.is_some_and(|t| t > granted))
        {
            match event {
                Event::PointerTo { .. } | Event::Scroll { .. } => return Delivery::Refused,
                _ => {
                    *self = Self::Closed;
                    return Delivery::Abort;
                }
            }
        }
        self.send(event, screen, now)
    }

    fn send(&mut self, event: &Event, screen: Screen, now: Instant) -> Delivery {
        if matches!(event, Event::Display(1..)) && matches!(self, Self::Waiting(_)) {
            *self = Self::Closed;
            return Delivery::Abort;
        }
        let Self::Active(writer) = self else {
            return Delivery::Refused;
        };
        // A late worker must not be able to revive a timed-out hold even
        // when the timer callback itself is queued behind this request.
        let result = if writer.screen != screen
            || (writer.held.any()
                && now.saturating_duration_since(writer.last) >= Duration::from_secs(2))
        {
            Delivery::Abort
        } else {
            writer.deliver(event, now)
        };
        if result == Delivery::Abort {
            *self = Self::Closed;
        }
        result
    }

    fn maintain(&mut self, screen: Screen, live: bool, now: Instant) -> bool {
        if let Self::Active(writer) = self {
            if writer.screen != screen || !writer.maintain(live, now) {
                *self = Self::Closed;
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    SendInput,
    Lab,
    Desktop,
}

fn configured(value: Option<&str>) -> Mode {
    match value {
        Some("lab") => Mode::Lab,
        Some("desktop") => Mode::Desktop,
        _ => Mode::SendInput,
    }
}

#[cfg(windows)]
pub(crate) fn mode() -> Mode {
    static MODE: std::sync::LazyLock<Mode> =
        std::sync::LazyLock::new(|| configured(std::env::var("RM_INPUT_HID").ok().as_deref()));
    *MODE
}

#[cfg(windows)]
pub(crate) fn lab() -> bool {
    mode() == Mode::Lab
}

// The core decides supervision before hello. Never choose a device on a
// handler without a dedicated worker (and thus no lease maintenance).
#[cfg(windows)]
pub(crate) fn desktop_enabled() -> bool {
    static ENABLED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        cfg!(target_arch = "x86_64")
            && mode() == Mode::Desktop
            && crate::input::default_on(std::env::var("RM_INPUT_WORKER").ok().as_deref())
    });
    *ENABLED
}

#[cfg(windows)]
pub(crate) fn supervised() -> bool {
    mode() != Mode::SendInput
}

// Never redirect a missing display's press to the primary monitor. A
// release may still belong to the original device, even after a resize.
pub(crate) fn needs_display(event: &Event) -> bool {
    matches!(
        event,
        Event::PointerTo { .. }
            | Event::PointerBy { .. }
            | Event::Scroll { .. }
            | Event::Button { down: true, .. }
            | Event::ButtonAt { down: true, .. }
            | Event::Touch {
                phase: TouchPhase::Down | TouchPhase::Move,
                ..
            }
    )
}

#[cfg(windows)]
pub(crate) enum Action {
    Native,
    Handled,
    Refused,
}

#[cfg(all(windows, target_arch = "x86_64"))]
enum Connection {
    Pending(desktop::DesktopScope),
    Active(desktop::DesktopScope, regular::Router<device::Device>),
    Fallback(desktop::DesktopScope),
    /// Desktop is locked or on a secure desktop (e.g. Winlogon / UAC). The HID
    /// handle is closed so no kernel HID reports can reach Winlogon; native
    /// SendInput handles the lock screen / UAC until an unlocked local desktop
    /// is active again and a fresh `DesktopScope` is acquired.
    Suspended,
    Closed,
}

/// One delivery decision per record. The lab backend below has its own,
/// strictly window-bound authorization and never uses the native fallback.
#[cfg(windows)]
pub(crate) struct Desktop {
    #[cfg(target_arch = "x86_64")]
    connection: Connection,
    permission: Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>,
}

#[cfg(windows)]
impl Desktop {
    pub(crate) fn start() -> Result<Option<Self>, String> {
        if mode() != Mode::Desktop {
            return Ok(None);
        }
        if !desktop_enabled() {
            status::set("error", None, Some("worker-or-platform"));
            return Err("desktop HID requires Windows x64 and the serial input worker".into());
        }
        #[cfg(not(target_arch = "x86_64"))]
        return Err("desktop HID requires Windows x64".into());
        #[cfg(target_arch = "x86_64")]
        {
            // If unlock_for() just unlocked Windows on this thread, move back
            // from Winlogon to Default before checking the input desktop.
            crate::desk::follow();
            let connection = match desktop::DesktopScope::acquire() {
                Some(scope) => Connection::Pending(scope),
                None => {
                    tracing::info!(
                        "desktop HID starting suspended until unlocked local desktop is active"
                    );
                    Connection::Suspended
                }
            };
            Ok(Some(Self {
                connection,
                permission: None,
            }))
        }
    }

    pub(crate) fn bind(&mut self, live: std::sync::Arc<dyn Fn() -> bool + Send + Sync>) {
        self.permission = Some(live);
    }

    pub(crate) fn native_button(&mut self, button: Button, held: bool) {
        #[cfg(target_arch = "x86_64")]
        if let Connection::Active(_, router) = &mut self.connection {
            router.native_button(button, held);
        }
    }

    pub(crate) fn closed(&self) -> bool {
        #[cfg(target_arch = "x86_64")]
        return matches!(self.connection, Connection::Closed);
        #[cfg(not(target_arch = "x86_64"))]
        true
    }

    pub(crate) fn is_suspended(&self) -> bool {
        #[cfg(target_arch = "x86_64")]
        return matches!(self.connection, Connection::Suspended);
        #[cfg(not(target_arch = "x86_64"))]
        false
    }

    pub(crate) fn close(&mut self, reason: &'static str) {
        #[cfg(target_arch = "x86_64")]
        if !matches!(self.connection, Connection::Closed) {
            self.connection = Connection::Closed;
            status::set("revoked", None, Some(reason));
            tracing::info!(reason, "desktop input stopped for this connection");
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn suspend(&mut self, reason: &'static str) {
        if !matches!(self.connection, Connection::Closed | Connection::Suspended) {
            self.connection = Connection::Suspended;
            status::set("fallback", Some("sendinput"), Some(reason));
            tracing::info!(
                reason,
                "desktop HID suspended for lock or secure desktop; using SendInput"
            );
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn try_resume(&mut self, native_held: bool) -> bool {
        if !matches!(self.connection, Connection::Suspended) || native_held {
            return false;
        }
        // Move the input worker thread back from Winlogon to Default if unlocked.
        crate::desk::follow();
        let Some(scope) = desktop::DesktopScope::acquire() else {
            return false;
        };
        self.connection = Connection::Pending(scope);
        status::set("waiting", None, Some("resumed"));
        tracing::info!("unlocked local desktop active again; desktop HID ready");
        true
    }

    /// Returns `false` when the caller should release any held native keys/buttons
    /// (on close or immediately upon transitioning from active HID to suspended).
    pub(crate) fn maintain(&mut self, held: bool, native_held: bool) -> bool {
        #[cfg(not(target_arch = "x86_64"))]
        return false;
        #[cfg(target_arch = "x86_64")]
        {
            if matches!(self.connection, Connection::Closed) {
                return false;
            }
            if !self.permission.as_ref().is_some_and(|live| live()) {
                self.close("authorization");
                return false;
            }
            match &mut self.connection {
                Connection::Closed => false,
                Connection::Suspended => {
                    self.try_resume(native_held);
                    true
                }
                Connection::Pending(scope) | Connection::Fallback(scope) => {
                    if !scope.maintain_valid() {
                        self.suspend("secure-desktop");
                        return false;
                    }
                    true
                }
                Connection::Active(scope, router) => {
                    if !scope.maintain_valid() {
                        self.suspend("secure-desktop");
                        return false;
                    }
                    if !router.maintain(held, Instant::now()) {
                        self.close("lease");
                        return false;
                    }
                    true
                }
            }
        }
    }

    pub(crate) fn route(
        &mut self,
        area: Option<crate::display::Area>,
        event: &Event,
        native_held: bool,
    ) -> Action {
        #[cfg(not(target_arch = "x86_64"))]
        return Action::Refused;
        #[cfg(target_arch = "x86_64")]
        {
            use regular::Route;
            if matches!(self.connection, Connection::Closed) {
                return Action::Refused;
            }
            if !self.permission.as_ref().is_some_and(|live| live()) {
                self.close("authorization");
                return Action::Refused;
            }
            if matches!(self.connection, Connection::Suspended) && !self.try_resume(native_held) {
                return Action::Native;
            }
            // Permission is checked both on dequeue and after potentially slow
            // setup. A spectator never opens the device or consumes a lease.
            if matches!(self.connection, Connection::Pending(_)) {
                let Connection::Pending(scope) =
                    std::mem::replace(&mut self.connection, Connection::Suspended)
                else {
                    unreachable!();
                };
                if !scope.valid_full() {
                    status::set("fallback", Some("sendinput"), Some("secure-desktop"));
                    tracing::info!(
                        "desktop HID suspended before open for lock or secure desktop; using SendInput"
                    );
                    return Action::Native;
                }
                self.connection = match device::Device::open_desktop() {
                    Ok((device, version)) => {
                        let route = version.label();
                        tracing::info!(route, "desktop input connected");
                        status::set("active", Some(route), None);
                        Connection::Active(
                            scope,
                            regular::Router::with_version(device, version, Instant::now()),
                        )
                    }
                    Err(error) => {
                        tracing::warn!(%error, "HID could not start, using SendInput for this connection");
                        status::set("fallback", Some("sendinput"), Some("device-unavailable"));
                        Connection::Fallback(scope)
                    }
                };
            }
            let scope_ok = match &self.connection {
                Connection::Active(scope, _) | Connection::Fallback(scope) => scope.valid(),
                _ => false,
            };
            if !scope_ok {
                self.suspend("secure-desktop");
                return Action::Refused;
            }
            if !self.permission.as_ref().is_some_and(|live| live()) {
                self.close("authorization");
                return Action::Refused;
            }
            let screen = match &self.connection {
                Connection::Active(_, router) if router.needs_screen(event) => {
                    area.and_then(geometry).filter(|s| guard::screen() == Some((s.0, s.1)))
                }
                _ => None,
            };
            let result = match &mut self.connection {
                Connection::Active(_, router) => router.send(event, screen, Instant::now()),
                Connection::Fallback(_) => Route::Native,
                _ => return Action::Refused,
            };
            match result {
                Route::Native => Action::Native,
                Route::Report(id) => {
                    status::report(id);
                    // A release on its original device need not have
                    // positioned the pointer. Only ID 1 carries a target.
                    if id != 1 && matches!(event, Event::ButtonAt { .. }) {
                        Action::Refused
                    } else {
                        Action::Handled
                    }
                }
                Route::Ignore => Action::Handled,
                Route::Refuse => Action::Refused,
                Route::Failed => {
                    self.close("device-or-lease");
                    Action::Refused
                }
            }
        }
    }
}

#[cfg(windows)]
pub(crate) struct Backend {
    #[cfg(target_arch = "x86_64")]
    connection: Session<device::Device, guard::Scope>,
    received: Option<i64>,
    granted: i64,
}

#[cfg(all(windows, target_arch = "x86_64"))]
impl Port for device::Device {
    fn write(&mut self, report: Report) -> bool {
        self.submit(report).is_ok()
    }
    fn write_nkro(&mut self, report: NkroReport) -> bool {
        self.submit_nkro(report).is_ok()
    }
    fn heartbeat(&mut self) -> bool {
        device::Device::heartbeat(self).is_ok()
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
impl Target for guard::Scope {
    fn valid(&self, point: Option<Pixel>) -> bool {
        guard::Scope::valid(self, point)
    }

    fn cursor(&self) -> Option<Pixel> {
        use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut point = windows::Win32::Foundation::POINT::default();
        // SAFETY: local output storage. The owning scope checks the input
        // desktop and the resulting client point again before submission.
        unsafe { GetCursorPos(&mut point) }.ok()?;
        Some((point.x, point.y))
    }
}

#[cfg(windows)]
impl Backend {
    pub(crate) fn open() -> Result<Option<Self>, String> {
        if !lab() {
            return Ok(None);
        }
        if !crate::input::default_on(std::env::var("RM_INPUT_WORKER").ok().as_deref()) {
            return Err("the HID lab requires the serial input worker".into());
        }
        if crate::desk::locked() {
            return Err("the HID lab requires an unlocked local console".into());
        }
        #[cfg(not(target_arch = "x86_64"))]
        return Err("the HID lab requires Windows x64".into());
        #[cfg(target_arch = "x86_64")]
        {
            // BEGIN checks ABI v2 without producing any input. A missing
            // device fails the connection before any client controls it.
            let port =
                device::Device::open().map_err(|e| format!("cannot start HID lab v2: {e:#}"))?;
            tracing::info!("HID lab waiting for a locally armed hid-receiver window");
            status::set("waiting", None, Some("lab"));
            Ok(Some(Self {
                connection: Session::Waiting(port),
                received: None,
                granted: 0,
            }))
        }
    }

    pub(crate) fn revoke(&mut self) {
        #[cfg(target_arch = "x86_64")]
        if !matches!(self.connection, Session::Closed) {
            self.connection = Session::Closed;
            status::set("revoked", None, Some("lab"));
            tracing::info!("HID lab stopped for this connection");
        }
    }

    pub(crate) fn maintain(&mut self, area: Option<crate::display::Area>, live: bool) {
        #[cfg(target_arch = "x86_64")]
        {
            let Some(screen) = area.and_then(geometry) else {
                self.revoke();
                return;
            };
            let now = Instant::now();
            if matches!(self.connection, Session::Waiting(_)) {
                self.connection.arm(
                    screen,
                    live,
                    || guard::Scope::acquire(screen.0, screen.1),
                    now,
                );
                if matches!(self.connection, Session::Active(_)) {
                    self.granted = crate::input_timing::qpc();
                    status::set("active", Some("hid-v2"), None);
                    tracing::info!("HID lab active for the local receiver");
                }
            }
            if !self.connection.maintain(screen, live, now) {
                status::set("revoked", None, Some("lab"));
                tracing::warn!("HID lab authorization, foreground or device lease ended");
            }
        }
    }

    pub(crate) fn begin(&mut self, received: i64) {
        self.received = Some(received);
    }

    pub(crate) fn send(&mut self, area: Option<crate::display::Area>, event: &Event) -> bool {
        #[cfg(not(target_arch = "x86_64"))]
        return false;
        #[cfg(target_arch = "x86_64")]
        {
            let Some(screen) = area.and_then(geometry) else {
                self.revoke();
                return false;
            };
            let result = self.connection.queued(
                event,
                screen,
                Instant::now(),
                self.received.take(),
                self.granted,
            );
            if result == Delivery::Abort {
                status::set("revoked", None, Some("lab"));
                tracing::warn!("HID lab input stopped, reconnect to start a new trial");
            }
            if result == Delivery::Accepted {
                status::report(match event {
                    Event::Key { .. } => 2,
                    Event::ButtonAt { .. } | Event::PointerTo { .. } => 1,
                    _ => 3,
                });
            }
            result == Delivery::Accepted
        }
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn geometry(area: crate::display::Area) -> Option<Screen> {
    let screen = Screen(area.width, area.height);
    (area.left == 0 && area.top == 0 && screen.supported()).then_some(screen)
}

#[cfg(test)]
#[path = "hid/tests.rs"]
mod tests;
