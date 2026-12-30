use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::{GrantError, assembly_live};

#[test]
fn assembly_requires_a_current_open_generation_before_its_deadline() {
    let (owner, live) = watch::channel(true);
    let later = Instant::now() + Duration::from_secs(60);
    assert!(assembly_live(&live, later).is_ok());
    assert!(matches!(assembly_live(&live, Instant::now()), Err(GrantError::Expired)));
    owner.send_replace(false);
    assert!(matches!(assembly_live(&live, later), Err(GrantError::Revoked)));
    owner.send_replace(true);
    assert!(matches!(assembly_live(&live, later), Err(GrantError::Revoked)));

    let (owner, live) = watch::channel(true);
    drop(owner);
    assert!(matches!(assembly_live(&live, later), Err(GrantError::Revoked)));
}
