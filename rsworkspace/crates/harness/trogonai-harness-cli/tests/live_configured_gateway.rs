//! Explicitly approved configured-provider acceptance against a retained profile.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use trogonai_harness_agent::permission_review::{AutomaticReviewProvider, automatic_reviewer_for};
use trogonai_harness_auth::SelectedCredential;
use trogonai_harness_config::settings_parse::{SettingsLayer, SettingsReader};
use trogonai_harness_contracts::provider::{
    ProviderError, ProviderRequest, RequestOptions, StreamEvent, ToolChoice, VerifiedImages,
};
use trogonai_harness_gateway::ConfiguredStreamTiming;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_host_native::{BlockingTimer, NativeHttpTransport, SystemClock};
use trogonai_harness_permissions::auto_review::ReviewTiming;
use trogonai_harness_permissions::classification::{
    Action, CommandAction, Decision, ProvenBindings, ReviewOrigin, ReviewRequest, ReviewTurnContext,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::prior_tool_results::PriorToolResults;
use trogonai_harness_permissions::root_context::RootUserContext;
use trogonai_harness_permissions::target::{CallTarget, CallTargets, TargetRole};
use trogonai_harness_types::{Credential, CredentialSource, Message, ModelId, ToolCall, ToolCallId, ToolName};

const MODEL: &str = "openai/gpt-5.6-luna";
const GATEWAY: &str = "https://ai-gateway.vercel.sh/v1";

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn retained_home() -> PathBuf {
    assert_eq!(
        std::env::var("TROGONAI_AGENT_LIVE_CONFIGURED_APPROVED").as_deref(),
        Ok("1"),
        "this ignored test requires explicit live-provider approval"
    );
    let path = std::env::var_os("TROGONAI_AGENT_LIVE_CONFIGURED_HOME")
        .map(PathBuf::from)
        .expect("set the retained dedicated configured profile");
    let metadata = std::fs::symlink_metadata(&path).expect("the retained profile must exist");
    assert!(metadata.is_dir(), "the retained profile cannot be a symlink");
    assert_eq!(metadata.permissions().mode() & 0o077, 0);
    let canonical = path.canonicalize().unwrap();
    let allowed = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(4)
        .unwrap()
        .join(".trogonai/live")
        .canonicalize()
        .unwrap();
    assert!(canonical.starts_with(allowed));
    assert!(canonical.file_name().is_some_and(|name| name == "home"));
    if let Some(normal_home) = std::env::var_os("HOME") {
        assert!(canonical != PathBuf::from(normal_home).canonicalize().unwrap());
    }
    canonical
}

fn request(prompt: &str, output_limit: u32) -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new(MODEL).unwrap(),
        messages: vec![Message::user(prompt)],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::None,
        options: RequestOptions {
            max_output_tokens: Some(output_limit),
            deadline: Some(Duration::from_secs(30)),
            ..Default::default()
        },
        images: VerifiedImages::none(),
    }
}

#[test]
#[ignore = "requires explicit approval, an approved Gateway key, and a retained configured profile"]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn approved_configured_gateway_streams_cancels_and_reviews_a_read_only_command() {
    let home = retained_home();
    let settings = SettingsReader::new(SettingsLayer::Profile)
        .read_json(&std::fs::read_to_string(home.join(".trogonai-agent/settings.json")).unwrap())
        .expect("validated retained configured settings");
    let registry = settings.providers.as_ref().expect("configured profile definitions");
    let provider = settings
        .active_provider()
        .bind(registry)
        .expect("bound configured identity");
    let bundle = trogonai_harness_agent::configured_route::bundle(provider, registry)
        .expect("the profile selects a configured provider");
    assert_eq!(
        bundle.spec().base_url,
        GATEWAY,
        "live approval is limited to the documented Gateway API"
    );
    let key = std::env::var("AI_GATEWAY_API_KEY")
        .ok()
        .filter(|key| !key.is_empty())
        .expect("inject the approved key via environment only");
    let credential = SelectedCredential::new(Credential::new(&key).unwrap(), CredentialSource::Configured);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let timer: Arc<dyn Timer> = Arc::new(BlockingTimer);
    let transport = NativeHttpTransport::with_timeout(Duration::from_secs(30));
    let stream = trogonai_harness_agent::configured_route::stream_provider(
        provider,
        registry,
        transport.clone(),
        Some(credential.token.clone()),
        ConfiguredStreamTiming::new(Arc::clone(&clock), Arc::clone(&timer)),
        CancelToken::new(),
        None,
    );
    let (text, event_count) = block_on(async {
        let mut events = stream
            .stream(request(
                "Reply with exactly TROGONAI_CONFIGURED_STREAM_OK. Do not call tools.",
                32,
            ))
            .await
            .unwrap_or_else(|_| panic!("the approved configured stream failed; credential details are not logged"));
        let mut text = String::new();
        let mut content_events = 0;
        let mut finished = false;
        while let Some(event) = events.next().await {
            match event
                .unwrap_or_else(|_| panic!("the approved configured stream failed; provider details are not logged"))
            {
                StreamEvent::Content(delta) => {
                    text.push_str(&delta);
                    content_events += 1;
                }
                StreamEvent::Finished(_) => finished = true,
                StreamEvent::ToolCallStarted { .. } | StreamEvent::ToolArguments { .. } => {
                    panic!("the marker prompt unexpectedly requested a tool")
                }
                StreamEvent::Reasoning(_) => {}
            }
        }
        assert!(finished);
        (text, content_events)
    });
    assert!(text.contains("TROGONAI_CONFIGURED_STREAM_OK"));
    assert!(event_count > 0);
    eprintln!("Configured live: native stream emitted content events and a completed turn");

    let cancel = CancelToken::new();
    let stream = trogonai_harness_agent::configured_route::stream_provider(
        provider,
        registry,
        transport.clone(),
        Some(credential.token.clone()),
        ConfiguredStreamTiming::new(Arc::clone(&clock), Arc::clone(&timer)),
        cancel.clone(),
        None,
    );
    block_on(async {
        let mut events = stream
            .stream(request(
                "Print the integers from one to one thousand separated by spaces. Do not call tools.",
                384,
            ))
            .await
            .unwrap_or_else(|_| panic!("the approved cancellation request failed; credential details are not logged"));
        loop {
            match events.next().await {
                Some(Ok(StreamEvent::Content(delta))) if !delta.is_empty() => break,
                Some(Ok(StreamEvent::Reasoning(_) | StreamEvent::Content(_))) => {}
                _ => panic!("the cancellation prompt did not reach a live content event"),
            }
        }
        cancel.cancel();
        let settled = async {
            while let Some(event) = events.next().await {
                if matches!(event, Err(ProviderError::Cancelled)) {
                    return;
                }
                assert!(
                    !matches!(event, Ok(StreamEvent::Finished(_))),
                    "the turn completed instead of observing cancellation"
                );
            }
            panic!("the configured stream ended without its cancellation outcome");
        };
        match select(Box::pin(settled), Box::pin(timer.sleep(Duration::from_secs(5)))).await {
            Either::Left(((), _)) => {}
            Either::Right(_) => {
                panic!("mid-stream configured cancellation did not settle promptly")
            }
        }
    });
    eprintln!("Configured live: CancelToken settled after an actual native content event");

    let reviewer = automatic_reviewer_for(
        AutomaticReviewProvider::bound(provider, registry),
        Some(&credential),
        transport,
        &trogonai_harness_gateway::GatewayEndpoint::production(),
        &settings.review_backend(),
        Arc::new(Tracer::disabled()),
        ReviewTiming::new(clock, timer),
    )
    .expect("production configured factory reviewer");
    let model = ModelId::new(MODEL).unwrap();
    let target = ToolCallId::new("read-only-review").unwrap();
    let pending = Message::assistant(
        None,
        vec![ToolCall::local(
            target.clone(),
            ToolName::new("bash").unwrap(),
            serde_json::json!({"command":"printf TROGONAI_REVIEW_OK"}).to_string(),
        )],
    );
    let targets = CallTargets::one(TargetRole::Target, CallTarget::new("printf TROGONAI_REVIEW_OK"));
    let root =
        RootUserContext::from_verified_requests("Print TROGONAI_REVIEW_OK without changing anything.", &[], true)
            .unwrap();
    let request = ReviewRequest {
        review_turn: ReviewTurnContext {
            model: &model,
            pending_assistant: &pending,
            target_call_id: &target,
            origin: ReviewOrigin::Root,
            review_attempt_available: true,
            trusted_root_context: root.as_str(),
            current_turn_untrusted_messages: &[],
            current_root_request: root.current_request(),
            calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
        },
        proven_bindings: ProvenBindings::default(),
        prior_tool_results: PriorToolResults::default(),
        targets: &targets,
        action: Action::Command(CommandAction {
            command: "printf TROGONAI_REVIEW_OK",
            resolved_cwd: "/workspace",
            background: false,
            target_os: TargetOs::Linux,
        }),
    };
    let verdict =
        block_on(reviewer.review(&request)).expect("the approved configured reviewer returned no valid verdict");
    assert_eq!(verdict.decision, Decision::Clear);
    std::fs::write(home.join("configured-acceptance.internal.trogonai.md"), format!("Native configured Gateway stream completed with {event_count} content events.\nMid-stream CancelToken settled.\nProduction bound configured permission factory returned clear for exact read-only command printf TROGONAI_REVIEW_OK.\nNo tool was executed.\nRetained profile unchanged.\n")).unwrap();
    eprintln!("Configured live: bound production permission reviewer cleared the exact command; no tool executed");
    eprintln!(
        "Configured gaps: this is provider/reviewer acceptance, not human permission callbacks or browser consent"
    );
}
