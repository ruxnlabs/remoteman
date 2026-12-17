//! Bind the normal desktop to one console logon and connection. A desktop
//! switch between samples can still go unobserved.

use super::guard;
use std::cell::Cell;

pub(super) struct DesktopScope {
    // A failed session or desktop check revokes this scope even after an unlock.
    logon: Cell<Option<guard::ConsoleSession>>,
}

fn current() -> Option<guard::ConsoleSession> {
    let logon = guard::console_logon()?;
    // Check the actual input desktop after the potentially slower WTS calls.
    guard::input_desktop().then_some(logon)
}

impl DesktopScope {
    pub(super) fn acquire() -> Option<Self> {
        Some(Self {
            logon: Cell::new(Some(current()?)),
        })
    }

    pub(super) fn valid(&self) -> bool {
        let Some(expected) = self.logon.get() else {
            return false;
        };
        if current() != Some(expected) {
            self.logon.set(None);
            return false;
        }
        true
    }
}
