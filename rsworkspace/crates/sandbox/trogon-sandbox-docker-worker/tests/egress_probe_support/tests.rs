use super::*;
use crate::teardown_docker_support::TeardownDocker;

#[tokio::test]
async fn removing_an_owned_fixture_kills_it_before_force_removal() -> anyhow::Result<()> {
    let id = "a".repeat(64);
    let owner = "egress-fixture-owner";
    let lease = "egress-fixture-lease";
    let fake = TeardownDocker::start(&id, &[(DOCKER_LABEL_OWNER, owner), (DOCKER_LABEL_LEASE_ID, lease)]).await?;
    let docker = fake.docker()?;

    remove_owned(&docker, &id, owner, Some(lease)).await?;

    assert_eq!(
        fake.requests(),
        [format!("kill {id}"), format!("remove {id}")],
        "fixture teardown must kill the running container before force removal"
    );
    Ok(())
}
