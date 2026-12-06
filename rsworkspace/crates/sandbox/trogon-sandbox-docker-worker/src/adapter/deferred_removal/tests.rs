use bollard::models::ContainerState;

use super::*;

fn inspected(id: &str, state: ContainerState) -> ContainerInspectResponse {
    ContainerInspectResponse {
        id: Some(id.to_string()),
        state: Some(state),
        ..Default::default()
    }
}

#[test]
fn an_exited_container_is_stopped() -> anyhow::Result<()> {
    let state = ContainerState {
        running: Some(false),
        ..Default::default()
    };
    assert!(stopped("c1", &inspected("c1", state))?);
    Ok(())
}

#[test]
fn a_running_paused_or_restarting_container_is_not_stopped() -> anyhow::Result<()> {
    for state in [
        ContainerState {
            running: Some(true),
            ..Default::default()
        },
        ContainerState {
            running: Some(true),
            paused: Some(true),
            ..Default::default()
        },
        ContainerState {
            running: Some(false),
            restarting: Some(true),
            ..Default::default()
        },
        ContainerState::default(),
    ] {
        assert!(!stopped("c1", &inspected("c1", state))?);
    }
    Ok(())
}

#[test]
fn another_container_identity_is_refused() {
    let state = ContainerState {
        running: Some(false),
        ..Default::default()
    };
    assert!(stopped("c1", &inspected("c2", state)).is_err());
}
