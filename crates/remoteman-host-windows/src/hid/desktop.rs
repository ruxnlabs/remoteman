//! Bind the normal desktop to one console logon and connection.
//!
//! Security model (fail-closed):
//! - `acquire()` runs the full WTS session verification (`WTSClientProtocolType`
//!   and `WTSSessionInfoEx`) plus `input_desktop()` and snapshots the process-wide
//!   `WM_WTSSESSION_CHANGE` watcher epoch.
//! - On the per-event hot path (`valid()`), if the session watcher is alive and
//!   its epoch has not changed, we verify the active console session directly
//!   from `KUSER_SHARED_DATA` (`WTSGetActiveConsoleSessionId`), remote-session
//!   metrics (`SM_REMOTESESSION`, `SM_REMOTECONTROL`), and `input_desktop()`
//!   (`WinSta0\Default` + `UOI_IO`), avoiding the ~4 ms synchronous WTS RPCs.
//! - Any session-change notification (lock, logoff, disconnect, remote control,
//!   session switch) bumps the epoch and revokes the scope immediately and
//!   permanently, even if the session is later unlocked.
//! - If the session watcher is unavailable or stops, `valid()` falls back
//!   fail-closed to the full synchronous WTS query.
//! - Background maintenance (`maintain_valid()`) additionally runs a full WTS
//!   re-verification periodically (every 500 ms) as defense in depth.

use std::cell::Cell;
use std::time::{Duration, Instant};

#[cfg(all(windows, target_arch = "x86_64"))]
use super::guard;

const FULL_REVERIFY_INTERVAL: Duration = Duration::from_millis(500);
const FAST_RECHECK_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct LogonId {
    pub(super) id: u32,
    pub(super) logon_time: i64,
    pub(super) connect_time: i64,
}

pub(super) trait SessionChecks {
    fn session_epoch(&self) -> Option<u64>;
    fn console_logon(&self) -> Option<LogonId>;
    fn console_fast(&self, session_id: u32) -> bool;
    fn input_desktop(&self) -> bool;
}

#[derive(Clone, Copy)]
struct ActiveScope {
    logon: LogonId,
    watcher_epoch: Option<u64>,
    last_fast_check: Instant,
    last_full_check: Instant,
}

pub(super) struct ScopeMachine<C> {
    // A failed session or desktop check revokes this scope permanently,
    // even after a subsequent unlock.
    state: Cell<Option<ActiveScope>>,
    checks: C,
}

impl<C: SessionChecks> ScopeMachine<C> {
    pub(super) fn acquire(checks: C, now: Instant) -> Option<Self> {
        let epoch_before = checks.session_epoch();
        let logon = checks.console_logon()?;
        if !checks.input_desktop() {
            return None;
        }
        // Reject if a session transition raced with acquire().
        if epoch_before.is_some() && checks.session_epoch() != epoch_before {
            return None;
        }
        Some(Self {
            state: Cell::new(Some(ActiveScope {
                logon,
                watcher_epoch: epoch_before,
                last_fast_check: now,
                last_full_check: now,
            })),
            checks,
        })
    }

    /// Hot-path check for every input event. Always checks the lock-free WTS
    /// session-change epoch, and caches the Win32 station/desktop + console
    /// syscalls for `FAST_RECHECK_INTERVAL` (20 ms) while the epoch is unchanged.
    pub(super) fn valid_fast(&self, now: Instant) -> bool {
        let Some(mut active) = self.state.get() else {
            return false;
        };
        let ok = match active.watcher_epoch {
            Some(expected_epoch) => match self.checks.session_epoch() {
                Some(now_epoch) if now_epoch == expected_epoch => {
                    if now.saturating_duration_since(active.last_fast_check) < FAST_RECHECK_INTERVAL {
                        true
                    } else {
                        let checked = self.checks.console_fast(active.logon.id)
                            && self.checks.input_desktop()
                            && self.checks.session_epoch() == Some(expected_epoch);
                        if checked {
                            active.last_fast_check = now;
                            self.state.set(Some(active));
                        }
                        checked
                    }
                }
                // A WTS session-change event fired: revoke immediately.
                Some(_) => false,
                // Watcher died: fail closed to full synchronous WTS query.
                None => self.full_check(active.logon),
            },
            // Watcher was unavailable at acquire(): fail closed to full WTS query.
            None => self.full_check(active.logon),
        };
        if !ok {
            self.state.set(None);
        }
        ok
    }

    /// Full synchronous WTS + desktop verification (used on initial device open
    /// and periodically during background maintenance).
    pub(super) fn valid_full(&self, now: Instant) -> bool {
        let Some(mut active) = self.state.get() else {
            return false;
        };
        if let Some(expected_epoch) = active.watcher_epoch
            && let Some(now_epoch) = self.checks.session_epoch()
            && now_epoch != expected_epoch
        {
            self.state.set(None);
            return false;
        }
        let ok = self.full_check(active.logon)
            && active
                .watcher_epoch
                .is_none_or(|e| self.checks.session_epoch().is_none_or(|n| n == e));
        if ok {
            active.last_fast_check = now;
            active.last_full_check = now;
            self.state.set(Some(active));
        } else {
            self.state.set(None);
        }
        ok
    }

    /// Maintenance check: always runs fast check, plus full WTS re-verification
    /// at most once per `FULL_REVERIFY_INTERVAL`.
    pub(super) fn maintain_valid(&self, now: Instant) -> bool {
        let Some(active) = self.state.get() else {
            return false;
        };
        if now.saturating_duration_since(active.last_full_check) >= FULL_REVERIFY_INTERVAL {
            self.valid_full(now)
        } else {
            self.valid_fast(now)
        }
    }

    fn full_check(&self, expected: LogonId) -> bool {
        self.checks.console_logon() == Some(expected) && self.checks.input_desktop()
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
struct Win32Checks;

#[cfg(all(windows, target_arch = "x86_64"))]
impl SessionChecks for Win32Checks {
    fn session_epoch(&self) -> Option<u64> {
        guard::session_epoch()
    }

    fn console_logon(&self) -> Option<LogonId> {
        guard::console_logon().map(|s| LogonId {
            id: s.id,
            logon_time: s.logon_time,
            connect_time: s.connect_time,
        })
    }

    fn console_fast(&self, session_id: u32) -> bool {
        guard::console_session_fast(session_id)
    }

    fn input_desktop(&self) -> bool {
        guard::input_desktop()
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub(super) struct DesktopScope(ScopeMachine<Win32Checks>);

#[cfg(all(windows, target_arch = "x86_64"))]
impl DesktopScope {
    pub(super) fn acquire() -> Option<Self> {
        ScopeMachine::acquire(Win32Checks, Instant::now()).map(Self)
    }

    pub(super) fn valid(&self) -> bool {
        self.0.valid_fast(Instant::now())
    }

    pub(super) fn valid_full(&self) -> bool {
        self.0.valid_full(Instant::now())
    }

    pub(super) fn maintain_valid(&self) -> bool {
        self.0.maintain_valid(Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    const LOGON_A: LogonId = LogonId {
        id: 1,
        logon_time: 100,
        connect_time: 200,
    };
    const LOGON_B: LogonId = LogonId {
        id: 2,
        logon_time: 300,
        connect_time: 400,
    };

    struct FakeChecks {
        epoch: Cell<Option<u64>>,
        logon: Cell<Option<LogonId>>,
        fast_ok: Cell<bool>,
        desktop_ok: Cell<bool>,
        wts_calls: Cell<u32>,
        fast_calls: Cell<u32>,
        desktop_calls: Cell<u32>,
    }

    impl FakeChecks {
        fn new() -> Rc<Self> {
            Rc::new(Self {
                epoch: Cell::new(Some(7)),
                logon: Cell::new(Some(LOGON_A)),
                fast_ok: Cell::new(true),
                desktop_ok: Cell::new(true),
                wts_calls: Cell::new(0),
                fast_calls: Cell::new(0),
                desktop_calls: Cell::new(0),
            })
        }
    }

    impl SessionChecks for Rc<FakeChecks> {
        fn session_epoch(&self) -> Option<u64> {
            self.epoch.get()
        }
        fn console_logon(&self) -> Option<LogonId> {
            self.wts_calls.set(self.wts_calls.get() + 1);
            self.logon.get()
        }
        fn console_fast(&self, session_id: u32) -> bool {
            self.fast_calls.set(self.fast_calls.get() + 1);
            self.fast_ok.get() && self.logon.get().is_some_and(|l| l.id == session_id)
        }
        fn input_desktop(&self) -> bool {
            self.desktop_calls.set(self.desktop_calls.get() + 1);
            self.desktop_ok.get()
        }
    }

    #[test]
    fn hot_path_avoids_wts_rpcs_while_watcher_epoch_is_unchanged() {
        let f = FakeChecks::new();
        let t0 = Instant::now();
        let scope = ScopeMachine::acquire(f.clone(), t0).expect("acquire");
        assert_eq!(f.wts_calls.get(), 1);
        assert_eq!(f.fast_calls.get(), 0);
        assert_eq!(f.desktop_calls.get(), 1);

        // High-rate mouse ticks within the 20 ms cache window incur zero Win32 syscalls.
        for i in 0..100u64 {
            assert!(scope.valid_fast(t0 + Duration::from_micros(i * 150)));
        }
        assert_eq!(f.wts_calls.get(), 1, "no WTS RPCs on hot path");
        assert_eq!(f.fast_calls.get(), 0, "cached within 20 ms");
        assert_eq!(f.desktop_calls.get(), 1, "cached within 20 ms");

        // Once 20 ms elapses, station/desktop and console_fast re-validate once.
        assert!(scope.valid_fast(t0 + FAST_RECHECK_INTERVAL));
        assert_eq!(f.wts_calls.get(), 1);
        assert_eq!(f.fast_calls.get(), 1);
        assert_eq!(f.desktop_calls.get(), 2);

        // Subsequent ticks within the new 20 ms window stay cached.
        for _ in 0..50 {
            assert!(scope.valid_fast(t0 + FAST_RECHECK_INTERVAL + Duration::from_millis(5)));
        }
        assert_eq!(f.fast_calls.get(), 1);
        assert_eq!(f.desktop_calls.get(), 2);
    }

    #[test]
    fn session_change_event_permanently_revokes_even_if_unlocked_again() {
        let f = FakeChecks::new();
        let t0 = Instant::now();
        let scope = ScopeMachine::acquire(f.clone(), t0).expect("acquire");
        assert!(scope.valid_fast(t0));

        // Simulate WM_WTSSESSION_CHANGE (e.g. lock then unlock): revokes IMMEDIATELY even within
        // the 20 ms desktop-name cache window.
        f.epoch.set(Some(8));
        assert!(!scope.valid_fast(t0 + Duration::from_millis(1)));

        // Even if the epoch were somehow restored and session unlocked, stay revoked.
        f.epoch.set(Some(7));
        assert!(!scope.valid_fast(t0 + Duration::from_millis(2)));
        assert!(!scope.valid_full(t0 + Duration::from_secs(1)));
    }

    #[test]
    fn desktop_switch_or_console_change_revokes_permanently() {
        let f = FakeChecks::new();
        let t0 = Instant::now();
        let scope = ScopeMachine::acquire(f.clone(), t0).expect("acquire");
        f.desktop_ok.set(false);
        assert!(!scope.valid_fast(t0 + FAST_RECHECK_INTERVAL));
        f.desktop_ok.set(true);
        assert!(!scope.valid_fast(t0 + FAST_RECHECK_INTERVAL * 2));

        let f2 = FakeChecks::new();
        let scope2 = ScopeMachine::acquire(f2.clone(), t0).expect("acquire");
        f2.fast_ok.set(false);
        assert!(!scope2.valid_fast(t0 + FAST_RECHECK_INTERVAL));
        f2.fast_ok.set(true);
        assert!(!scope2.valid_fast(t0 + FAST_RECHECK_INTERVAL * 2));
    }

    #[test]
    fn missing_or_dead_watcher_fails_closed_to_synchronous_wts() {
        // Watcher unavailable at acquire().
        let f = FakeChecks::new();
        let t0 = Instant::now();
        f.epoch.set(None);
        let scope = ScopeMachine::acquire(f.clone(), t0).expect("acquire");
        assert_eq!(f.wts_calls.get(), 1);
        assert!(scope.valid_fast(t0));
        assert_eq!(f.wts_calls.get(), 2, "must fall back to WTS");

        // Watcher dies mid-session: immediately fails closed even inside 20 ms window.
        let f2 = FakeChecks::new();
        let scope2 = ScopeMachine::acquire(f2.clone(), t0).expect("acquire");
        assert!(scope2.valid_fast(t0));
        assert_eq!(f2.wts_calls.get(), 1);
        f2.epoch.set(None);
        assert!(scope2.valid_fast(t0 + Duration::from_millis(1)));
        assert_eq!(f2.wts_calls.get(), 2, "dead watcher must fall back to WTS");
        f2.logon.set(Some(LOGON_B));
        assert!(!scope2.valid_fast(t0 + Duration::from_millis(2)));
    }

    #[test]
    fn maintain_re_verifies_wts_periodically_without_blocking_fast_ticks() {
        let f = FakeChecks::new();
        let t0 = Instant::now();
        let scope = ScopeMachine::acquire(f.clone(), t0).expect("acquire");
        assert_eq!(f.wts_calls.get(), 1);

        assert!(scope.maintain_valid(t0 + Duration::from_millis(200)));
        assert_eq!(f.wts_calls.get(), 1);

        assert!(scope.maintain_valid(t0 + Duration::from_millis(500)));
        assert_eq!(f.wts_calls.get(), 2);

        assert!(scope.maintain_valid(t0 + Duration::from_millis(700)));
        assert_eq!(f.wts_calls.get(), 2);

        // Silent session drift caught on periodic full re-verify.
        f.logon.set(Some(LOGON_B));
        assert!(!scope.maintain_valid(t0 + Duration::from_millis(1000)));
        assert_eq!(f.wts_calls.get(), 3);
    }

    #[test]
    fn fresh_scope_can_be_acquired_after_lock_and_unlock_transition() {
        let f = FakeChecks::new();
        let t0 = Instant::now();
        let scope1 = ScopeMachine::acquire(f.clone(), t0).expect("initial acquire");
        assert!(scope1.valid_fast(t0));

        // Windows locks: WTS epoch bumps, session locked (logon=None), Winlogon desktop.
        f.epoch.set(Some(8));
        f.logon.set(None);
        f.desktop_ok.set(false);
        assert!(!scope1.valid_fast(t0 + Duration::from_millis(5)));
        assert!(ScopeMachine::acquire(f.clone(), t0 + Duration::from_secs(1)).is_none());

        // Windows unlocks back onto WinSta0\Default with a new WTS epoch.
        f.epoch.set(Some(9));
        f.logon.set(Some(LOGON_A));
        f.desktop_ok.set(true);
        // Old scope stays revoked, but a fresh scope acquires cleanly.
        assert!(!scope1.valid_fast(t0 + Duration::from_secs(2)));
        let scope2 = ScopeMachine::acquire(f.clone(), t0 + Duration::from_secs(2))
            .expect("re-acquire after unlock");
        assert!(scope2.valid_fast(t0 + Duration::from_secs(2)));
    }
}
