use super::*;
use crate::teardown_docker_support::TeardownDocker;

#[tokio::test]
async fn observer_cleanup_kills_the_running_observer_before_force_removal() -> anyhow::Result<()> {
    let container = "a".repeat(64);
    let workload = "b".repeat(64);
    let lease = "observer-fixture-lease";
    let fixture_owner = "observer-fixture-owner";
    let image = format!("sha256:{}", "c".repeat(64));
    let fake = TeardownDocker::start(
        &container,
        &[
            (OBSERVER_OWNER, fixture_owner),
            ("sandbox.test.observer/workload", workload.as_str()),
            ("sandbox.test.observer/lease", lease),
        ],
    )
    .await?;
    let observer = Observer {
        docker: fake.docker()?,
        binding: Binding {
            container: workload,
            lease: lease.to_owned(),
            owner: "workload-owner".to_owned(),
            image: image.clone(),
            init_pid: 1,
            started_at: "2026-01-01T00:00:00Z".to_owned(),
            retained_capabilities: BTreeSet::new(),
            retained_mask: 0,
        },
        active: Mutex::new(Some(container.clone())),
        containers: Mutex::new(vec![container.clone()]),
        image,
        fixture_owner: fixture_owner.to_owned(),
        nonce: Mutex::new(None),
        gate: Mutex::new(()),
        executions: AtomicUsize::new(0),
    };

    observer.cleanup().await?;

    assert_eq!(
        fake.requests(),
        [format!("kill {container}"), format!("remove {container}")],
        "observer teardown must kill the running container before force removal"
    );
    Ok(())
}
