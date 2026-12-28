use super::*;
use crate::teardown_docker_support::TeardownDocker;

#[tokio::test]
async fn named_fixture_removal_kills_the_container_before_force_removal() -> anyhow::Result<()> {
    let id = "a".repeat(64);
    let fake = TeardownDocker::start(&id, &[]).await?;
    let docker = fake.docker()?;

    remove_container(&docker, &id).await;

    assert_eq!(
        fake.requests(),
        [format!("kill {id}"), format!("remove {id}")],
        "named fixture teardown must kill the running container before force removal"
    );
    Ok(())
}
