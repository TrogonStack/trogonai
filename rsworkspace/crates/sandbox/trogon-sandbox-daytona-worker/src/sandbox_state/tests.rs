use super::*;

#[test]
fn states_parse_from_their_snake_case_names() -> Result<(), serde_json::Error> {
    let running: SandboxState = serde_json::from_str("\"running\"")?;
    assert_eq!(running, SandboxState::Running);
    let failed: SandboxState = serde_json::from_str("\"failed\"")?;
    assert_eq!(failed, SandboxState::Failed);
    let unknown: SandboxState = serde_json::from_str("\"somethingnew\"")?;
    assert_eq!(unknown, SandboxState::Unknown);
    Ok(())
}

#[test]
fn only_dead_end_states_are_failed() {
    for state in [
        SandboxState::Lost,
        SandboxState::Failed,
        SandboxState::Deleted,
        SandboxState::Deleting,
    ] {
        assert!(state.is_failed(), "{state:?}");
    }
    for state in [
        SandboxState::Running,
        SandboxState::Stopped,
        SandboxState::Booting,
        SandboxState::Unknown,
    ] {
        assert!(!state.is_failed(), "{state:?}");
    }
}
