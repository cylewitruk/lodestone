//! A blocking counting semaphore: [`Permits::take`] waits until one of `n` permits is free and
//! holds it until the returned guard drops.

use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// How often [`Permits::take_unless`] checks whether to stop waiting.
const STOP_POLL: Duration = Duration::from_millis(50);

pub struct Permits {
    free: Mutex<usize>,
    freed: Condvar,
}

impl Permits {
    pub fn new(n: usize) -> Self {
        Self {
            free: Mutex::new(n),
            freed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, usize> {
        self.free.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn take(&self) -> Permit<'_> {
        self.take_unless(|| false)
            .expect("waits until a permit is free")
    }

    /// [`Self::take`], or `None` once `stop` holds while no permit is free.
    pub fn take_unless(&self, stop: impl Fn() -> bool) -> Option<Permit<'_>> {
        let mut free = self.lock();
        while *free == 0 {
            if stop() {
                return None;
            }
            free = self
                .freed
                .wait_timeout(free, STOP_POLL)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        *free -= 1;
        Some(Permit(self))
    }
}

pub struct Permit<'a>(&'a Permits);

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.lock() += 1;
        self.0.freed.notify_one();
    }
}
