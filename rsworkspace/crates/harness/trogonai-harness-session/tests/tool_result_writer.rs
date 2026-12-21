//! Delegated result writers cannot widen the session capability they came from.
#![allow(clippy::unwrap_used)]

use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{
    ChildStoreError, ManagedChildKind, ManagedName, Mode, SessionChildCapability,
};

#[test]
fn delegated_result_writers_can_write_only_tool_results() {
    block_on(async {
        let root = MemoryPrivateDir::new();
        let capability = SessionChildCapability::init(root, "/session", Mode::Writable)
            .await
            .unwrap();
        let mut writer = capability.tool_results_writer().unwrap();
        let name = ManagedName::new("result.txt").unwrap();
        writer
            .atomic_replace(ManagedChildKind::ToolResults, &name, b"text")
            .await
            .unwrap();
        assert_eq!(writer.allowed_kind(), Some(ManagedChildKind::ToolResults));
        assert!(matches!(
            writer
                .atomic_replace(ManagedChildKind::SubagentControl, &name, b"refused")
                .await,
            Err(ChildStoreError::OutsideCapability(ManagedChildKind::ToolResults))
        ));
    });
}

#[test]
fn read_only_sessions_cannot_delegate_a_result_writer() {
    block_on(async {
        let capability = SessionChildCapability::init(MemoryPrivateDir::new(), "/session", Mode::ReadOnly)
            .await
            .unwrap();
        assert!(matches!(
            capability.tool_results_writer(),
            Err(ChildStoreError::ReadOnly)
        ));
    });
}

#[test]
fn subagent_control_authority_cannot_be_promoted_to_result_storage() {
    block_on(async {
        let capability =
            SessionChildCapability::init_subagent_control(MemoryPrivateDir::new(), "/session", Mode::Writable)
                .await
                .unwrap();
        assert!(matches!(
            capability.tool_results_writer(),
            Err(ChildStoreError::OutsideCapability(ManagedChildKind::SubagentControl))
        ));
    });
}

#[test]
fn legacy_route_authority_cannot_be_reinterpreted_as_a_session_writer() {
    block_on(async {
        let capability = SessionChildCapability::init_legacy_route(
            MemoryPrivateDir::new(),
            "/legacy",
            ManagedChildKind::ToolResults,
            Mode::Writable,
        )
        .await
        .unwrap();
        assert!(matches!(
            capability.tool_results_writer(),
            Err(ChildStoreError::OutsideLegacyRoot)
        ));
    });
}
