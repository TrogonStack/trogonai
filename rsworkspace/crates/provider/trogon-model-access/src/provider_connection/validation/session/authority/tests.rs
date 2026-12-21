use super::*;
use std::time::Duration;

#[tokio::test]
async fn lost_or_replaced_approval_never_restores_an_old_grant() {
    let (owner, signal) = watch::channel(true);
    let acquire = || ApprovalLease::acquire(&signal, Instant::now() + Duration::from_secs(60));
    let first = acquire();
    first.require_live().unwrap();
    owner.send_replace(false);
    assert!(acquire().require_live().is_err());
    owner.send_replace(true);
    assert!(first.require_live().is_err());
    let second = acquire();
    second.require_live().unwrap();
    drop(owner);
    assert!(second.require_live().is_err());
    assert!(acquire().require_live().is_err());
    tokio::time::timeout(Duration::from_secs(1), second.withdrawn())
        .await
        .unwrap();
}
