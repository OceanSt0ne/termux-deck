//! A one-shot mutual-exclusion flag for background work.
//!
//! The GUIs keep a single worker running at a time (a launch, a download, a
//! prefix kill). A [`TaskLock`] is the "a background task is already running"
//! guard: the worker holds a [`TaskLockGuard`] for its whole lifetime and the
//! flag clears on drop, even when the worker panics. [`TaskLock::force_unlock`]
//! exists for the kill/cleanup path that must never leave the UI stuck.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A shared, cloneable boolean that tracks whether a worker is running.
#[derive(Debug, Clone, Default)]
pub struct TaskLock {
    busy: Arc<AtomicBool>,
}

impl TaskLock {
    /// A new, unlocked task lock.
    pub fn new() -> Self {
        Self::default()
    }

    /// Is a worker currently holding the lock?
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// Try to become the running worker. Returns `None` when one already is.
    pub fn try_lock(&self) -> Option<TaskLockGuard> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| TaskLockGuard { lock: self.clone() })
    }

    /// Clear the flag even if a guard is still alive.
    ///
    /// Idempotent. A later [`Drop`] of that guard is harmless.
    pub fn force_unlock(&self) {
        self.busy.store(false, Ordering::Release);
    }
}

/// Held by the running worker; releasing it clears the lock.
#[derive(Debug)]
pub struct TaskLockGuard {
    lock: TaskLock,
}

impl Drop for TaskLockGuard {
    fn drop(&mut self) {
        self.lock.force_unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_is_refused_while_held() {
        let lock = TaskLock::new();
        assert!(!lock.is_busy());
        let guard = lock.try_lock().expect("first lock");
        assert!(lock.is_busy());
        assert!(lock.try_lock().is_none());
        drop(guard);
        assert!(!lock.is_busy());
    }

    #[test]
    fn dropping_the_guard_releases_the_lock() {
        let lock = TaskLock::new();
        {
            let _guard = lock.try_lock().expect("first lock");
            assert!(lock.is_busy());
        }
        assert!(!lock.is_busy());
        assert!(lock.try_lock().is_some());
    }

    #[test]
    fn force_unlock_releases_while_a_guard_lives() {
        let lock = TaskLock::new();
        let guard = lock.try_lock().expect("first lock");
        assert!(lock.is_busy());

        lock.force_unlock();
        assert!(!lock.is_busy());
        // The stale guard's later Drop is harmless (idempotent unlock).
        drop(guard);
        assert!(!lock.is_busy());
    }

    #[test]
    fn guard_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<TaskLockGuard>();
    }
}
