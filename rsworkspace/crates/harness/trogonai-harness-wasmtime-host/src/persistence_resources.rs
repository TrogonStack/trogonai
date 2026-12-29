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
mod tests {
    use super::PersistenceResources;

    #[test]
    fn suspension_and_shared_leases_exclude_each_other_per_host() -> Result<(), &'static str> {
        let resources = PersistenceResources::new(1);
        let other = PersistenceResources::new(1);
        let lease = resources.acquire().ok_or("lease")?;
        let retained = lease.clone();
        drop(lease);
        assert!(resources.acquire().is_none());
        assert!(resources.clone().try_suspend().is_none());
        drop(retained);
        let guard = resources.try_suspend().ok_or("suspend")?;
        assert!(resources.clone().acquire().is_none());
        assert!(resources.try_suspend().is_none());
        assert!(other.acquire().is_some());
        drop(guard);
        let _lease = resources.acquire().ok_or("released")?;
        assert!(resources.acquire().is_none());
        Ok(())
    }

    #[test]
    fn cancelled_and_failed_suspensions_release_the_original_budget() {
        use std::task::{Context, Poll, Waker};
        let mut context = Context::from_waker(Waker::noop());
        for limit in [0, 1, usize::MAX] {
            let resources = PersistenceResources::new(limit);
            let attempt = async |wait: bool| {
                let _guard = resources.try_suspend().ok_or("busy")?;
                if wait {
                    std::future::pending::<()>().await;
                }
                Err::<(), _>("failed")
            };
            let mut pending = Box::pin(attempt(true));
            assert!(pending.as_mut().poll(&mut context).is_pending());
            assert!(resources.acquire().is_none());
            drop(pending);
            assert_eq!(
                std::pin::pin!(attempt(false)).poll(&mut context),
                Poll::Ready(Err("failed"))
            );
            assert!(resources.try_suspend().is_some());
            assert_eq!(resources.acquire().is_some(), limit > 0);
        }
    }
}
