//! Process, PTY, and task ownership contract regression tests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogonai_harness_wasmtime_host::{ComponentRole, ContractPackage, ContractVersion, validate_role_registration};

const VALUES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-tool-0.2.0/execution-values.wit"
));
const PROCESS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-tool-0.2.0/process.wit"
));
const PTY: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-tool-0.2.0/pty.wit"
));
const WORLDS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-tool-0.2.0/worlds.wit"
));
const ACTIVE_WORLDS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../wit/worlds.wit"));

#[test]
fn running_commands_have_bounded_single_consumer_output_and_owned_completion() {
    assert!(PROCESS.contains("resource running-command"));
    assert!(PROCESS.contains("stream<result<event, execution-error>>"));
    assert!(PROCESS.contains("total-bytes: u64"));
    assert!(PROCESS.contains("truncated: bool"));
    for operation in ["write-input:", "close-input:", "cancel:", "wait:"] {
        assert!(PROCESS.contains(operation), "missing process operation: {operation}");
    }
}

#[test]
fn exit_status_cannot_claim_both_code_and_signal() {
    assert!(VALUES.contains("variant exit-status"));
    assert!(VALUES.contains("code(s32)"));
    assert!(VALUES.contains("signal(u32)"));
}

#[test]
fn pty_sessions_keep_job_control_inside_the_host() {
    for operation in ["write:", "close-input:", "resize:", "next-event:", "close:"] {
        assert!(PTY.contains(operation), "missing PTY operation: {operation}");
    }
    assert!(PTY.contains("shell-ready,"));
    assert!(PTY.contains("command-started,"));
    assert!(!PTY.contains("shell-ready(u32)"));
    assert!(!PTY.contains("command-started(u32)"));
}

#[test]
fn pty_values_do_not_grant_process_start() {
    let pty_world = WORLDS
        .split("world pty-tool")
        .nth(1)
        .expect("PTY world")
        .split('}')
        .next()
        .expect("PTY world body");
    assert!(pty_world.contains("import execution-values"));
    assert!(pty_world.contains("import pty"));
    assert!(!pty_world.contains("import process"));
}

#[test]
fn the_tool_package_is_active_but_pty_is_not_among_its_active_worlds() {
    assert_eq!(
        validate_role_registration(ComponentRole::Tool, ContractPackage::Tool, ContractVersion::V0_1_0),
        Ok(())
    );
    assert!(!ACTIVE_WORLDS.contains("import trogonstack:trogonai-tool/pty"));
    assert!(!ACTIVE_WORLDS.contains("import pty;"));
}

#[test]
fn orchestration_tasks_remain_guest_owned() {
    assert!(!WORLDS.contains("managed-tasks"));
    assert!(!WORLDS.contains("task-handle"));
}
