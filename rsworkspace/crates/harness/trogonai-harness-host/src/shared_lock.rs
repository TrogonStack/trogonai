//! The one way the in-memory hosts and doubles take a lock they share across threads.

/// Takes `mutex`.
#[expect(
    clippy::expect_used,
    reason = "a poisoned lock means another thread already panicked mid-update"
)]
pub(crate) fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().expect("a lock poisoned by an earlier panic")
}
