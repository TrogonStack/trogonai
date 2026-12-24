//! Serializing reload-shaped work.

use std::sync::Mutex;

/// Serializes reload-shaped work on one runtime.
#[derive(Debug, Default)]
pub struct ReloadGuard(Mutex<()>);

impl ReloadGuard {
    /// Takes the guard, unless another reload is already running.
    pub fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
