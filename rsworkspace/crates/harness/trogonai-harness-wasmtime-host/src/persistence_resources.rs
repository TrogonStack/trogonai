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
    pub fn acquire(&self) -> Option<Arc<Lease>> {
        #[expect(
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
