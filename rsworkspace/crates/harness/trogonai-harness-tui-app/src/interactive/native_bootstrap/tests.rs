//! Tests for native bootstrap.

use std::sync::{Arc, Mutex};

use trogonai_harness_core::app::{AppRuntimeComposition as _, LaunchResumeTarget};
use trogonai_harness_core::app_bootstrap_runtime::{BootstrapApplication, CapabilityProviders};
use trogonai_harness_core::app_session_runtime::ResumeViewSurface;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::secrets::NoSecretStore;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Mode};
use trogonai_harness_interaction::app_session_runtime::ResumeViewStage;
use trogonai_harness_mcp::elicitation::Capabilities as ElicitationCapabilities;
use trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_render::transcript_blocks::TranscriptEntry;
use trogonai_harness_render::transcript_runtime::TranscriptRuntime;

use super::{NativeBootstrapProviders, TranscriptResumeSurface};

#[test]
fn transcript_resume_surface_appends_trusted_cached_bytes() {
    let mut transcript = TranscriptRuntime::default();
    let mut surface = TranscriptResumeSurface(&mut transcript);
    let entry = surface.append_cached_view("cached resume screen\n");
    assert_eq!(entry, 1);
    assert_eq!(transcript.next_entry_id(), entry + 1);
}

/// Providers whose MCP load hands back one runtime, recording the
/// elicitation capabilities it was asked for.
fn providers(recorded: &Arc<Mutex<Option<ElicitationCapabilities>>>) -> NativeBootstrapProviders {
    let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(FixedClock::new());
    let timer: Arc<dyn trogonai_harness_host::Timer> = Arc::new(FixedTimer::on(FixedClock::new()));
    let files = Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new());
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let seen = Arc::clone(recorded);
    NativeBootstrapProviders::new(
        Arc::new(trogonai_harness_cli::ask::test_fixtures::test_missing_key_startup(
            "rust/test1",
            trogonai_harness_config::MaxAgentSteps::from_count(4),
        )),
        Arc::new(trogonai_harness_host::MapEnvironment::new()),
        files.clone(),
        Arc::new(move |capabilities| {
            *seen.lock().expect("the capability record") = Some(capabilities);
            Ok(Some(McpRuntime::new(capabilities)))
        }),
        std::rc::Rc::new(trogonai_harness_cli::ask::mcp_seams::AskMcpSeams::new(
            home.clone(),
            Arc::new(trogonai_harness_host::memory::OfflineTransport),
            Arc::new(NoSecretStore),
            clock.clone(),
            timer.clone(),
            Arc::new(FixedEntropy::zeroed()),
            "test",
        )),
        CancelToken::new(),
        trogonai_harness_host::memory::memory_host(trogonai_harness_host::memory::MemoryFileSystem::new()),
        clock,
        timer,
        Arc::new(Tracer::disabled()),
        Arc::new(Mutex::new(RenderTheme::default())),
        false,
    )
}

/// Bootstrap drives this under `futures_executor::block_on`, and that
/// executor refuses to be entered from inside itself. Preparing the loaded
/// runtime on an executor of its own therefore took the whole TUI down with
/// `EnterError` as soon as a server was configured -- and only then, since
/// a profile declaring none returns before there is anything to prepare.
#[test]
fn loading_the_interactive_mcp_runtime_does_not_nest_an_executor() {
    let recorded = Arc::new(Mutex::new(None));
    let mut providers = providers(&recorded);

    let loaded = futures_executor::block_on(async { CapabilityProviders::load_mcp_runtime(&mut providers).await });

    assert!(
        loaded.expect("the runtime loads").is_some(),
        "the configured runtime has to survive being prepared"
    );
}

/// A server only sends `elicitation/create` in a mode the client announced
/// during `initialize`, so an interactive run that announces none can never
/// be asked anything, however well the footer panel works.
#[test]
fn the_interactive_bootstrap_announces_both_elicitation_modes() {
    let recorded = Arc::new(Mutex::new(None));
    let mut providers = providers(&recorded);

    let _ = futures_executor::block_on(async { CapabilityProviders::load_mcp_runtime(&mut providers).await });

    assert_eq!(
        *recorded.lock().expect("the capability record"),
        Some(ElicitationCapabilities { form: true, url: true })
    );
}

#[test]
fn required_servers_keep_the_startup_failure_barrier() {
    for required in [false, true] {
        let recorded = Arc::new(Mutex::new(None));
        let mut providers = providers(&recorded);
        providers.load_mcp_runtime = Arc::new(move |capabilities| {
            let mut runtime = McpRuntime::new(capabilities);
            runtime
                .add_server(trogonai_harness_mcp::contract::ServerConfig {
                    name: "wire".to_owned(),
                    transport: trogonai_harness_mcp::contract::McpTransport::Http,
                    url: Some("http://127.0.0.1:1/mcp".to_owned()),
                    required,
                    ..trogonai_harness_mcp::contract::ServerConfig::default()
                })
                .expect("valid configured server");
            Ok(Some(runtime))
        });
        let result = futures_executor::block_on(CapabilityProviders::load_mcp_runtime(&mut providers));
        if required {
            assert!(
                result.is_err_and(|error| { error.contains("required MCP server failed before publication: wire") })
            );
            assert!(!providers.pending_optional_mcp);
        } else {
            let runtime = result.expect("optional connection is deferred").unwrap();
            assert!(providers.pending_optional_mcp);
            assert_eq!(
                runtime.servers[0].state,
                trogonai_harness_mcp::server_runtime::catalog::ServerState::Disconnected
            );
        }
    }
}

#[test]
fn a_refused_resume_view_admission_is_reported_once_by_the_resume_that_follows() {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        drop(runtime.writable.lock().unwrap().take());
        runtime.launch.lock().unwrap().requested_resume = Some(LaunchResumeTarget::Id("no-such-session".to_owned()));
        let mut app = super::NativeBootstrapApplication::for_pending_skills_poll(runtime, env!("CARGO_PKG_VERSION"));

        let stage = futures_executor::block_on(app.stage_requested_resume_view());

        assert!(
            matches!(stage, ResumeViewStage::None),
            "a refused session has no view to stage"
        );
        assert!(runtime.resume_view_admission.lock().unwrap().is_none());

        runtime.start_resumed_session_warmup();

        let reports = runtime
            .transcript
            .lock()
            .unwrap()
            .entries()
            .iter()
            .filter(
                |entry| matches!(entry, TranscriptEntry::SemanticNotice { body, .. } if body.contains("saved session")),
            )
            .count();
        assert_eq!(
            reports, 1,
            "one refusal is one report, not one at startup and one at the resume"
        );
    });
}
