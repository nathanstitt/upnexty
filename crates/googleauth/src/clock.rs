//! The time source and the cancellation signal of a running device flow.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};

/// The clock that expiry and polling use. Tests give a fake one, so they can
/// sit either side of an expiry boundary and poll without sleeping.
pub trait Clock: Send + Sync + 'static {
    /// The current instant.
    fn now(&self) -> Timestamp;

    /// Waits for `period`, or until `cancel` fires. Returns `false` if it
    /// was cancelled.
    fn sleep(&self, period: SignedDuration, cancel: &CancelToken) -> bool;
}

/// The real clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn sleep(&self, period: SignedDuration, cancel: &CancelToken) -> bool {
        let period = Duration::try_from(period).unwrap_or(Duration::ZERO);
        !cancel.wait_timeout(period)
    }
}

/// A cancellation flag that a sleeping thread wakes on.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<CancelInner>);

#[derive(Debug, Default)]
struct CancelInner {
    cancelled: Mutex<bool>,
    wake: Condvar,
}

impl CancelToken {
    /// A token that is not cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels, and wakes every thread in [`CancelToken::wait_timeout`].
    pub fn cancel(&self) {
        *self.lock() = true;
        self.0.wake.notify_all();
    }

    /// True after [`CancelToken::cancel`].
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.lock()
    }

    /// Waits up to `timeout` for a cancel. Returns `true` if cancelled.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let guard = self.lock();
        let (guard, _) = self
            .0
            .wake
            .wait_timeout_while(guard, timeout, |cancelled| !*cancelled)
            .unwrap_or_else(PoisonError::into_inner);
        *guard
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, bool> {
        // A bool cannot be left half-written, so a poisoned lock is usable.
        self.0
            .cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}
