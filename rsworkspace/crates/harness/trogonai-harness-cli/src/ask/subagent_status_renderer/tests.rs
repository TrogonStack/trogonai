//! Unit tests for the `ask::subagent_status_renderer` module.

use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;

use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::config::ReasoningEffort;

use crate::ask::run::{AskContext, ProcessQueuedPromptError, ProcessQueuedPromptFn};
use crate::ask::test_fixtures::{TestAskConfigDeps, test_prompt_run_deps_with_process, test_save_under_memory_home};

use super::*;
use std::sync::Arc;
use trogonai_harness_host::memory::MemoryFileSystem;

fn sample_status() -> SubagentStatus {
    SubagentStatus {
        session_title: Some("reviewer".into()),
        model: "openai/gpt-5".into(),
        effort: ReasoningEffort::Auto,
        input_tokens: 4_000,
        context_window: Some(100_000),
    }
}

fn with_persisted_ask_context<Body, Out>(body: Body) -> Out
where
    Body: FnOnce(&mut AskContext<'_, OfflineTransport>) -> Out,
{
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async { Ok(()) })
                as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_with_process(process);
    test_save_under_memory_home(&mut deps);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    futures_executor::block_on(ctx.initialize_session_stores()).expect("session stores open");
    body(&mut ctx)
}

#[test]
fn render_includes_context_and_session_segments_when_enabled() {
    with_persisted_ask_context(|ctx| {
        ctx.statusline_context = true;
        ctx.statusline_session = true;
        ctx.statusline_workspace = true;
        ctx.statusline_identity.borrow_mut().set_enabled(true);
        futures_executor::block_on(
            ctx.statusline_identity
                .borrow_mut()
                .refresh(&ctx.workspace_root.to_string_lossy()),
        );
        let renderer = AskSubagentStatusRenderer::new(ctx);
        let mut buf = [0_u8; 256];
        let line = renderer.render(&mut buf, &sample_status());
        assert!(line.contains("gpt-5"));
        assert!(line.contains("reviewer"));
        assert!(line.contains("4k/100k"));
        assert!(line.contains("/w"));
    });
}

#[test]
fn render_omits_context_when_statusline_context_is_disabled() {
    with_persisted_ask_context(|ctx| {
        ctx.statusline_context = false;
        ctx.statusline_session = true;
        let renderer = AskSubagentStatusRenderer::new(ctx);
        let mut buf = [0_u8; 256];
        let line = renderer.render(&mut buf, &sample_status());
        assert!(line.contains("reviewer"));
        assert!(!line.contains("4k/100k"));
    });
}

#[test]
fn render_omits_session_title_when_statusline_session_is_disabled() {
    with_persisted_ask_context(|ctx| {
        ctx.statusline_context = true;
        ctx.statusline_session = false;
        let renderer = AskSubagentStatusRenderer::new(ctx);
        let mut buf = [0_u8; 256];
        let line = renderer.render(&mut buf, &sample_status());
        assert!(line.contains("4k/100k"));
        assert!(!line.contains("reviewer"));
    });
}

#[test]
fn render_omits_workspace_until_statusline_workspace_is_enabled() {
    with_persisted_ask_context(|ctx| {
        ctx.statusline_workspace = false;
        ctx.statusline_context = true;
        ctx.statusline_identity.borrow_mut().set_enabled(true);
        futures_executor::block_on(
            ctx.statusline_identity
                .borrow_mut()
                .refresh(&ctx.workspace_root.to_string_lossy()),
        );
        let renderer = AskSubagentStatusRenderer::new(ctx);
        let mut buf = [0_u8; 256];
        let line = renderer.render(&mut buf, &sample_status());
        assert!(!line.contains("/w"));
    });
}

#[test]
fn render_includes_git_branch_when_workspace_identity_is_refreshed() {
    let files = Arc::new(
        MemoryFileSystem::new()
            .with_directory("/workspace")
            .with_file("/workspace/.git/HEAD", "ref: refs/heads/feature/ask\n"),
    );
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async { Ok(()) })
                as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_with_process(process);
    deps.files = files.clone() as Arc<dyn trogonai_harness_host::FileSystem>;
    test_save_under_memory_home(&mut deps);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/workspace"));
    futures_executor::block_on(ctx.initialize_session_stores()).expect("session stores open");
    ctx.statusline_context = true;
    ctx.statusline_session = true;
    ctx.statusline_workspace = true;
    ctx.statusline_identity.borrow_mut().set_enabled(true);
    futures_executor::block_on(
        ctx.statusline_identity
            .borrow_mut()
            .refresh(&ctx.workspace_root.to_string_lossy()),
    );
    let renderer = AskSubagentStatusRenderer::new(&ctx);
    let mut buf = [0_u8; 256];
    let line = renderer.render(&mut buf, &sample_status());
    assert!(line.contains("feature/ask"));
    assert!(line.contains("/workspace"));
}

#[test]
fn render_omits_effort_when_the_model_does_not_advertise_reasoning() {
    with_persisted_ask_context(|ctx| {
        ctx.statusline_context = true;
        ctx.statusline_session = true;
        let renderer = AskSubagentStatusRenderer::new(ctx);
        let mut status = sample_status();
        status.effort = "high".parse().expect("a named effort");
        let mut buf = [0_u8; 256];
        let line = renderer.render(&mut buf, &status);
        assert!(line.contains("gpt-5"));
        assert!(!line.contains("high"));
    });
}
