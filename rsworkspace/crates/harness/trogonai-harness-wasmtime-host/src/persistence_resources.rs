//! Admission before retaining canonical locks or persistence resources.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Clone)]
pub(crate) struct PersistenceResources(Arc<Budget>);
struct Budget {
    used: AtomicUsize,
    limit: usize,
}
pub(crate) struct Lease(Arc<Budget>);

pub(crate) struct Suspension(Arc<Budget>);
impl Drop for Suspension {
    fn drop(&mut self) {
        self.0.used.store(0, Ordering::Release);
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.used.fetch_sub(1, Ordering::AcqRel);
    }
}
impl Default for PersistenceResources {
    fn default() -> Self {
        Self::new(128)
    }
}
impl PersistenceResources {
    pub fn new(limit: usize) -> Self {
        Self(Arc::new(Budget {
            used: AtomicUsize::new(0),
            limit,
        }))
    }
    /// Reserve an idle budget until settlement finishes. The checked increment in
    /// acquire cannot admit a lease at usize::MAX, even with an unlimited budget.
    pub(crate) fn try_suspend(&self) -> Option<Suspension> {
        self.0
            .used
            .compare_exchange(0, usize::MAX, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(Suspension(self.0.clone()))
    }

    pub fn acquire(&self) -> Option<Arc<Lease>> {
        #[allow(
            deprecated,
            reason = "`try_update` is stable since Rust 1.95, after this crate's MSRV of 1.90"
        )]
        self.0
            .used
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(1).filter(|next| *next <= self.0.limit)
            })
            .ok()?;
        Some(Arc::new(Lease(self.0.clone())))
    }
}

#[cfg(test)]
mod tests;
