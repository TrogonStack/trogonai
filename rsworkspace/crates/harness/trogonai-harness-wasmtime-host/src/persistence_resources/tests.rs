use std::task::{Context, Poll, Waker};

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
