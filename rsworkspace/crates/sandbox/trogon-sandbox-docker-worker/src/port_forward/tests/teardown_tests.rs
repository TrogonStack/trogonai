use super::*;
#[path = "../../../tests/teardown_docker_support/mod.rs"]
mod teardown_docker_support;
use teardown_docker_support::TeardownDocker;

#[tokio::test]
async fn removing_a_forward_fixture_kills_it_before_force_removal() -> anyhow::Result<()> {
    let id = "a".repeat(64);
    let fake = TeardownDocker::start(&id, &[]).await?;
    let container = Container {
        docker: fake.docker()?,
        id: id.clone(),
    };

    container.remove().await?;

    assert_eq!(
        fake.requests(),
        [format!("kill {id}"), format!("remove {id}")],
        "port-forward fixture teardown must kill the running container before force removal"
    );
    Ok(())
}
