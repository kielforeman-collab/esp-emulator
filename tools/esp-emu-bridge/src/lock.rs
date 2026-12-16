//! Poison-tolerant locking (audit high 11).
//!
//! Bridge mutexes guard plain data (queues, flags, the part
//! router); none of it has an invariant a panicking holder can
//! leave half-updated in a way that makes later use unsound —
//! the worst case is a queue missing an entry. The old
//! `.lock().unwrap()` everywhere meant one panic in any thread
//! poisoned its mutex and every later lock panicked too,
//! cascading a single fault into a dead bridge. `lock_poison`
//! recovers the guard instead: the fault stays where it
//! happened and the rest of the bridge keeps running.

use std::sync::{Condvar, Mutex, MutexGuard};

/// Extension trait so call sites read `mutex.lock_poison()`
/// where they read `mutex.lock().unwrap()` before.
pub trait LockPoison<T> {
    fn lock_poison(&self) -> MutexGuard<'_, T>;
}

impl<T> LockPoison<T> for Mutex<T> {
    fn lock_poison(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `Condvar::wait` with the same poison recovery.
pub fn wait_poison<'a, T>(condvar: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    condvar.wait(guard).unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// Audit high 11: a panic while holding the mutex must not
    /// make every later lock panic.
    #[test]
    fn poisoned_mutex_still_locks() {
        let m = Arc::new(Mutex::new(vec![1, 2, 3]));
        let m2 = m.clone();
        let panicked = std::thread::spawn(move || {
            let _guard = m2.lock_poison();
            panic!("fault while holding the lock");
        })
        .join();
        assert!(panicked.is_err());
        assert!(m.is_poisoned());
        // Data as the panicking holder left it, still usable.
        assert_eq!(*m.lock_poison(), vec![1, 2, 3]);
        m.lock_poison().push(4);
        assert_eq!(m.lock_poison().len(), 4);
    }

    #[test]
    fn wait_poison_recovers() {
        let m = Arc::new(Mutex::new(0u32));
        let m2 = m.clone();
        let _ = std::thread::spawn(move || {
            let _guard = m2.lock_poison();
            panic!("poison it");
        })
        .join();
        assert!(m.is_poisoned());
        let condvar = Condvar::new();
        let m3 = m.clone();
        let condvar2 = Arc::new(condvar);
        let cv = condvar2.clone();
        let waiter = std::thread::spawn(move || {
            let guard = m3.lock_poison();
            let guard = wait_poison(&cv, guard);
            *guard
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        condvar2.notify_all();
        assert_eq!(waiter.join().unwrap(), 0);
    }
}
