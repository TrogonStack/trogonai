use super::*;
use crate::teardown_docker_support::TeardownDocker;

#[tokio::test]
async fn preflight_workload_cleanup_kills_it_before_force_removal() -> anyhow::Result<()> {
    let id = "a".repeat(64);
    let owner = "preflight-owner";
    let lease = "preflight-lease";
    let fake = TeardownDocker::start(&id, &[(OWNER, owner), (LEASE, lease)]).await?;
    let workload = Workload {
        docker: fake.docker()?,
        id: id.clone(),
        owner: owner.to_owned(),
        lease: lease.to_owned(),
        image: "image".to_owned(),
    };

    workload.cleanup().await?;

    assert_eq!(
        fake.requests(),
        [format!("kill {id}"), format!("remove {id}")],
        "preflight teardown must kill the running workload before force removal"
    );
    Ok(())
}
