use super::*;
use trogon_sandbox_contract::{DispatchTarget, LeaseEpoch, LeaseId};

fn binding(daemon: &str) -> Result<Binding> {
    Ok(Binding {
        owner: "docker-fixture-owner".to_owned(),
        worker: "docker-fixture-worker".parse()?,
        daemon: daemon.to_owned(),
        pool: "/fixture/workspaces".into(),
        pool_device: 1,
        pool_inode: 2,
        tenant: "workspace-fixture-tenant".parse()?,
    })
}

#[test]
fn restores_exact_reservations_and_containers_after_restart() -> Result<()> {
    let state_dir = tempfile::tempdir()?;
    let identity = LeaseAttemptIdentity {
        lease_id: LeaseId::new("fixture"),
        provider: ProviderKind::LocalDocker,
        target: DispatchTarget {
            worker_id: "docker-fixture-worker".parse()?,
            attempt_id: "first-fixture-attempt".parse()?,
            epoch: Some(LeaseEpoch::FIRST),
        },
    };
    let tenant: TenantId = "workspace-fixture-tenant".parse()?;
    let repo = "test-repo".parse()?;
    let commit = "1".repeat(40).parse()?;
    let journal = Journal::open(state_dir.path(), binding("initial-daemon")?)?;
    let first = journal.reserve(&identity, &tenant, &repo, &commit)?;
    assert_eq!(journal.reserve(&identity, &tenant, &repo, &commit)?, first);
    assert!(
        journal
            .reserve(&identity, &"other-tenant".parse()?, &repo, &commit)
            .is_err()
    );
    assert!(
        journal
            .reserve(&identity, &tenant, &"other-repo".parse()?, &commit)
            .is_err()
    );
    let mut wrong_epoch = identity.clone();
    wrong_epoch.target.epoch = Some(LeaseEpoch::new(2)?);
    assert!(journal.reserve(&wrong_epoch, &tenant, &repo, &commit).is_err());

    journal.record_containers(
        &identity,
        &tenant,
        Containers {
            workload: "1".repeat(64),
            sidecar: Some("2".repeat(64)),
        },
    )?;
    drop(journal);

    assert!(Journal::open(state_dir.path(), binding("different-daemon")?).is_err());
    let journal = Journal::open(state_dir.path(), binding("initial-daemon")?)?;
    let mut records = journal.records()?;
    assert_eq!(records.len(), 1);
    let record = records.pop().context("fixture reservation missing after restart")?;
    assert_eq!(record.reservation, first.reservation);
    assert_eq!(
        record.containers.as_ref().map(|r| r.workload.as_str()),
        Some("1".repeat(64).as_str())
    );
    assert!(
        journal
            .record_containers(
                &identity,
                &tenant,
                Containers {
                    workload: "3".repeat(64),
                    sidecar: None,
                }
            )
            .is_err()
    );

    let mut next = wrong_epoch;
    next.target.attempt_id = "next-fixture-attempt".parse()?;
    let replacement = journal.reserve(&next, &tenant, &repo, &commit)?;
    journal.forget(&record)?;
    journal.forget(&record)?;
    assert_eq!(journal.records()?, [replacement]);
    Ok(())
}
