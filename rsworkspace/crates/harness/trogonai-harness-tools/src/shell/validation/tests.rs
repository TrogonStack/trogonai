use super::*;

#[test]
fn interact_chars_beyond_the_write_limit_are_refused_at_validation() {
    let oversized = "x".repeat(trogonai_harness_terminal::limits::MAX_WRITE_BYTES + 1);
    let input = Input {
        action: Action::Interact,
        command: None,
        cwd: None,
        profile: None,
        shell: None,
        tty: false,
        yield_time_ms: 5_000,
        timeout_ms: None,
        reload: false,
        session_id: Some("shell-r".to_owned()),
        chars: Some(oversized),
        keys: Vec::new(),
        force: false,
    };
    let message = validate(&input).expect_err("65537 bytes is not a write");
    assert!(message.contains("exceed"));
}

#[test]
fn interact_yield_time_beyond_the_wait_ceiling_is_refused() {
    let input = Input {
        action: Action::Interact,
        command: None,
        cwd: None,
        profile: None,
        shell: None,
        tty: false,
        yield_time_ms: trogonai_harness_tooling::managed_execution_contract::MAX_WAIT_CEILING_MS + 1,
        timeout_ms: None,
        reload: false,
        session_id: Some("shell-r".to_owned()),
        chars: None,
        keys: Vec::new(),
        force: false,
    };
    let message = validate(&input).expect_err("301000 ms is not a wait ceiling");
    assert!(message.contains("between 0 and 300000"));
}
