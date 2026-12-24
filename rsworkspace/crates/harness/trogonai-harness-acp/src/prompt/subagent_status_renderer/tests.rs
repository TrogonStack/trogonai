use std::rc::Rc;
use std::sync::Arc;

use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, OfflineTransport};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModeId, SubagentStatus};
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::fixture::{Collected, active_session, server_host, server_state_writing};
use crate::jsonrpc::RequestId;
use crate::prompt::context::{AcpContext, CapturedTurnPolicy};
use crate::prompt::subagent_test_support::{prompt_handles_with_subagent_store, turn_ctx};
use crate::prompt_seam::PromptRequest;
use crate::server::ServerHost;

use super::*;

fn turn_ctx_with_git_workspace() -> AcpContext<OfflineTransport> {
    let files = Arc::new(
        MemoryFileSystem::new()
            .with_directory("/workspace")
            .with_file("/workspace/.git/HEAD", "ref: refs/heads/feature/acp\n"),
    );
    let mut state = server_state_writing(Collected::default());
    state.host = Rc::new(ServerHost {
        files: files.clone() as Arc<dyn trogonai_harness_host::FileSystem>,
        ..server_host()
    });
    state.connection.borrow_mut().workspace_root =
        Some(WorkspaceRoot::new("/workspace").expect("an absolute workspace root"));
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    AcpContext::new(
        handles,
        CapturedTurnPolicy::captured_from(&PromptRequest {
            input: Default::default(),
            id: Some(RequestId::Integer(1)),
            params: None,
            mode: ModeId::new("inspect").expect("valid mode id"),
            permission_mode: PermissionMode::Ask,
        }),
    )
}

fn sample_status() -> SubagentStatus {
    SubagentStatus {
        session_title: Some("reviewer".into()),
        model: "openai/gpt-5".into(),
        effort: ReasoningEffort::Auto,
        input_tokens: 4_000,
        context_window: Some(100_000),
    }
}

#[test]
fn render_includes_model_context_and_session_title() {
    let ctx = turn_ctx(prompt_handles_with_subagent_store());
    let renderer = AcpSubagentStatusRenderer::new(Rc::new(RefCell::new(ctx)));
    let mut buf = [0_u8; 256];
    let line = renderer.render(&mut buf, &sample_status());
    assert!(line.contains("gpt-5"));
    assert!(line.contains("reviewer"));
    assert!(line.contains("4k/100k"));
}

#[test]
fn render_omits_workspace_until_identity_is_refreshed() {
    let ctx = turn_ctx(prompt_handles_with_subagent_store());
    let renderer = AcpSubagentStatusRenderer::new(Rc::new(RefCell::new(ctx)));
    let mut buf = [0_u8; 256];
    let line = renderer.render(&mut buf, &sample_status());
    assert!(!line.contains("/work/project"));
}

#[test]
fn render_includes_git_branch_when_identity_is_refreshed() {
    futures_executor::block_on(async {
        let ctx = turn_ctx_with_git_workspace();
        ctx.refresh_statusline_identity("/workspace").await;
        let renderer = AcpSubagentStatusRenderer::new(Rc::new(RefCell::new(ctx)));
        let mut buf = [0_u8; 256];
        let line = renderer.render(&mut buf, &sample_status());
        assert!(line.contains("feature/acp"));
        assert!(line.contains("/workspace"));
    });
}

#[test]
fn render_omits_context_ratio_when_window_is_none() {
    let ctx = turn_ctx(prompt_handles_with_subagent_store());
    let renderer = AcpSubagentStatusRenderer::new(Rc::new(RefCell::new(ctx)));
    let mut status = sample_status();
    status.context_window = None;
    let mut buf = [0_u8; 256];
    let line = renderer.render(&mut buf, &status);
    assert!(line.contains("gpt-5"));
    assert!(!line.contains('/'));
}

#[test]
fn render_omits_effort_when_the_model_does_not_advertise_reasoning() {
    let ctx = turn_ctx(prompt_handles_with_subagent_store());
    let renderer = AcpSubagentStatusRenderer::new(Rc::new(RefCell::new(ctx)));
    let mut status = sample_status();
    status.effort = "high".parse().expect("a named effort");
    let mut buf = [0_u8; 256];
    let line = renderer.render(&mut buf, &status);
    assert!(line.contains("gpt-5"));
    assert!(!line.contains("high"));
}
