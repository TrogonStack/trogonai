use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;

use trogon_sandbox_contract::{DispatchAttemptId, DispatchTarget, LeaseEpoch, LeaseId, ProviderKind, WorkerId};

use super::*;

#[test]
fn only_the_exact_tenant_attempt_epoch_and_operation_resolve() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
    let tenant = TenantId::new("git-tenant")?;
    let mut relay = GitRelay {
        tenant: tenant.clone(),
        socket_root: directory.path().to_path_buf(),
    };
    relay.resolve_root()?;
    let attempt = LeaseAttemptIdentity {
        lease_id: LeaseId::new("git-lease"),
        provider: ProviderKind::DarwinVm,
        target: DispatchTarget {
            worker_id: WorkerId::new("git-worker")?,
            attempt_id: DispatchAttemptId::new("git-attempt")?,
            epoch: Some(LeaseEpoch::FIRST),
        },
    };
    let fetch = GitCredentialOperation::Fetch;
    let fetch_path = relay
        .socket_root
        .join(darwin_git_relay_socket_name(&tenant, &attempt, fetch));
    let _listener = UnixListener::bind(&fetch_path)?;
    assert_eq!(relay.socket(&tenant, &attempt, fetch)?, fetch_path);
    assert!(relay.socket(&TenantId::new("other-tenant")?, &attempt, fetch).is_err());
    assert!(relay.socket(&tenant, &attempt, GitCredentialOperation::Push).is_err());
    let mut other_attempt = attempt.clone();
    other_attempt.target.attempt_id = DispatchAttemptId::new("other-attempt")?;
    assert!(relay.socket(&tenant, &other_attempt, fetch).is_err());
    let mut other_epoch = attempt.clone();
    other_epoch.target.epoch = Some(LeaseEpoch::new(2)?);
    assert!(relay.socket(&tenant, &other_epoch, fetch).is_err());
    other_epoch.target.epoch = None;
    assert!(relay.socket(&tenant, &other_epoch, fetch).is_err());
    fs::set_permissions(&relay.socket_root, fs::Permissions::from_mode(0o755))?;
    assert!(relay.socket(&tenant, &attempt, fetch).is_err());
    Ok(())
}
