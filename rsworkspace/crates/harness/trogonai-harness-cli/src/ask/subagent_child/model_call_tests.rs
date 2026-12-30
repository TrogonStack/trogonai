//! Child-turn tests for the model-call plugin on the ask path.

use super::tests::{
    CHILD, NoHostAuthority, ROOT, TOOL_CALL_TURN, open_child, open_writable_root_and_store, with_scripted_ask_context,
};
use super::*;
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_agent::model_call_plugin::ModelCallPlugin;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::ChildSessionStart;
use trogonai_harness_agent::subagent_execution::turn_context::SessionWrite;
use trogonai_harness_host::memory::{MemoryFileSystem, OfflineTransport, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::model_call_plugin::fixture;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host_native::model_call_component::ModelCallComponent;
use trogonai_harness_subagent::{AdmissionInput, OperationId};
use trogonai_harness_types::{SessionId, UnixMillis, WorkId};

use crate::ask::test_fixtures::SharedScriptedTransport;

const NOTE: &str = "[model-call-plugin] plugin note";
const CHILD_DONE: &str = concat!(
    "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"child done\"}\n\n",
    "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
    "data: [DONE]\n\n",
);
const PARENT_SECRET: &str = "parent-only-transcript-phrase";

fn plugin() -> ModelCallPlugin {
    let component = ModelCallComponent::from_bytes(fixture::component()).expect("the fixture loads");
    ModelCallPlugin::new(Arc::new(component))
}

fn request_bodies(transport: &SharedScriptedTransport) -> Vec<String> {
    transport
        .sent()
        .into_iter()
        .filter_map(|request| request.body.map(|body| String::from_utf8_lossy(&body).into_owned()))
        .collect()
}

fn run_child(
    transport: SharedScriptedTransport,
    prompt: &str,
    plugin: Option<ModelCallPlugin>,
    cancel: CancelToken,
    tools: bool,
) -> (Result<RunOutcome, ServiceError>, Vec<String>) {
    let mut outcome = Err(ServiceError::ProviderFailed);
    let mut bodies = Vec::new();
    with_scripted_ask_context(transport.clone(), |ctx| {
        if let Some(plugin) = plugin {
            *ctx.model_call_plugin.borrow_mut() = Some(plugin);
        }
        if tools {
            let memory = Arc::new(MemoryFileSystem::new().with_file("/w/needle.txt", "needle-phrase"));
            ctx.deps.tool_registry =
                crate::ask::test_fixtures::shipped_registry_over("/w/.managed-skills", "/w", &memory);
            ctx.files = Arc::clone(&memory) as Arc<dyn trogonai_harness_host::fs::FileSystem>;
            ctx.deps.host = trogonai_harness_host::Host::builder(
                trogonai_harness_host::Capabilities::current(),
                Arc::clone(&ctx.clock) as Arc<dyn trogonai_harness_host::Clock>,
                Arc::clone(&memory) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
                Arc::new(OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
                Arc::new(trogonai_harness_host::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
                Arc::new(trogonai_harness_host::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
            )
            .with_directories(memory as Arc<dyn trogonai_harness_host::DirectoryTree>)
            .build();
        }
        let host = ctx.session_host();
        let store = open_writable_root_and_store(ctx, &host);
        let mut opened = open_child(&store, &host);
        let start = ChildSessionStart {
            options: trogonai_harness_session::log::Options::default(),
            wait: trogonai_harness_session::HeldCommitWait {
                within: Duration::from_secs(5),
                clock: Arc::clone(&ctx.clock),
                timer: Arc::clone(&ctx.timer),
                cancel: ctx.cancel.clone(),
            },
        };
        let runner = AskChild::new(ctx);
        let runtime = Rc::new(Runtime::new(
            &store,
            &host,
            SessionId::new(ROOT).expect("a session id"),
            &NoHostAuthority,
            &start,
        ));
        runner.bind_shared(&runtime);
        let options = trogonai_harness_session::log::Options::default();
        let write = SessionWrite {
            options: &options,
            host: &host,
        };
        let mut turn = TurnContext::new(&mut opened, 8, write, Arc::new(Tracer::disabled()))
            .expect("a fresh child turn")
            .running_work(WorkId::new("r-work").expect("a work id"));
        let admission =
            AdmissionSnapshot::captured(AdmissionInput::new(ROOT, CHILD, "model")).expect("a child admission");
        let message = QueuedMessage::new(
            OperationId::new("r-work").expect("an operation id"),
            SessionId::new(ROOT).expect("a session id"),
            prompt,
            UnixMillis::new(1),
        );
        outcome = futures_executor::block_on(runner.run(&mut turn, message, admission, &cancel, &mut None));
        bodies = request_bodies(&transport);
    });
    (outcome, bodies)
}

#[test]
fn a_child_without_a_plugin_sends_no_plugin_note() {
    let transport = SharedScriptedTransport::new(
        ScriptedTransport::new().answering(ScriptedReply::new(200).body(CHILD_DONE.as_bytes())),
    );
    let (outcome, bodies) = run_child(transport, "say done", None, CancelToken::new(), false);
    assert_eq!(outcome, Ok(RunOutcome::Completed));
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(!bodies[0].contains("[model-call-plugin]"), "{}", bodies[0]);
}

#[test]
fn a_selected_plugin_appends_its_note_to_the_child_request() {
    let transport = SharedScriptedTransport::new(
        ScriptedTransport::new().answering(ScriptedReply::new(200).body(CHILD_DONE.as_bytes())),
    );
    let (outcome, bodies) = run_child(transport, "say done", Some(plugin()), CancelToken::new(), false);
    assert_eq!(outcome, Ok(RunOutcome::Completed));
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(bodies[0].contains(NOTE), "{}", bodies[0]);
    assert!(bodies[0].contains("say done"), "{}", bodies[0]);
    assert!(!bodies[0].contains(PARENT_SECRET), "{}", bodies[0]);
    assert!(!bodies[0].contains("rust-fixture-key"), "{}", bodies[0]);
    assert!(!bodies[0].contains("saw excerpt"), "{}", bodies[0]);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_plugin_abort_stops_the_child_before_the_denied_call() {
    let transport = SharedScriptedTransport::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(200).body(TOOL_CALL_TURN.as_bytes()))
            .answering(ScriptedReply::new(200).body(TOOL_CALL_TURN.as_bytes()))
            .answering(ScriptedReply::new(200).body(CHILD_DONE.as_bytes())),
    );
    let (outcome, bodies) = run_child(transport, "find the needle", Some(plugin()), CancelToken::new(), true);
    assert_eq!(outcome, Err(ServiceError::StepLimitReached));
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(bodies.iter().all(|body| body.contains(NOTE)), "{bodies:?}");
}

#[test]
fn a_cancelled_child_with_a_plugin_sends_no_model_call() {
    let transport = SharedScriptedTransport::new(
        ScriptedTransport::new().answering(ScriptedReply::new(200).body(CHILD_DONE.as_bytes())),
    );
    let cancel = CancelToken::new();
    cancel.cancel();
    let (outcome, bodies) = run_child(transport, "say done", Some(plugin()), cancel, false);
    assert_eq!(outcome, Err(ServiceError::Cancelled));
    assert!(bodies.is_empty(), "{bodies:?}");
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn sibling_children_keep_independent_plugin_call_numbers() {
    let shared = plugin();
    let first = SharedScriptedTransport::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(200).body(TOOL_CALL_TURN.as_bytes()))
            .answering(ScriptedReply::new(200).body(CHILD_DONE.as_bytes())),
    );
    let (first_outcome, first_bodies) = run_child(
        first,
        "sibling-alpha find the needle",
        Some(shared.clone()),
        CancelToken::new(),
        true,
    );
    assert_eq!(first_outcome, Ok(RunOutcome::Completed));
    assert_eq!(first_bodies.len(), 2, "{first_bodies:?}");

    let second = SharedScriptedTransport::new(
        ScriptedTransport::new().answering(ScriptedReply::new(200).body(CHILD_DONE.as_bytes())),
    );
    let (second_outcome, second_bodies) =
        run_child(second, "sibling-beta say done", Some(shared), CancelToken::new(), false);
    assert_eq!(second_outcome, Ok(RunOutcome::Completed), "{second_bodies:?}");
    assert_eq!(second_bodies.len(), 1, "{second_bodies:?}");
    assert!(second_bodies[0].contains(NOTE), "{}", second_bodies[0]);
    assert!(second_bodies[0].contains("sibling-beta"), "{}", second_bodies[0]);
    assert!(!second_bodies[0].contains("sibling-alpha"), "{}", second_bodies[0]);
    assert!(!first_bodies.iter().any(|body| body.contains("sibling-beta")));
}
