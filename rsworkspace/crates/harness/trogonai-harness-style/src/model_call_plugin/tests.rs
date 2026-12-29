use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures_executor::block_on;
use trogonai_harness_agent::model_call_hook::{
    CallMessages, ModelCallHook, ModelCallIndex, ModelCallReport, ModelStepReport,
};
use trogonai_harness_contracts::ProviderError;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::model_call_plugin::fixture;
use trogonai_harness_host_native::model_call_component::ModelCallComponent;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{
    Message, ModelId, ProviderId, ProviderReplay, ProviderSelection, ProviderUsage, StepId, ToolCall, ToolCallId,
    ToolName, ToolStatus,
};

use super::*;
use crate::session_files::SessionFiles;
use crate::transcript_file::TranscriptFile;

pub(crate) fn plugin() -> ModelCallPlugin {
    let component = ModelCallComponent::from_bytes(fixture::component()).expect("the fixture loads");
    ModelCallPlugin::new(Arc::new(component))
}

pub(crate) fn call(number: u64) -> ModelCallIndex {
    ModelCallIndex {
        turn: NonZeroU64::MIN,
        step: StepId::new(number),
        call: NonZeroU64::new(number).expect("nonzero"),
        attempt: NonZeroU32::MIN,
    }
}

fn conversation() -> Vec<Message> {
    let id = ToolCallId::new("c-1").expect("fixed id");
    let name = ToolName::from_static("bash");
    vec![
        Message::system("sys"),
        Message::user("hello"),
        Message::Assistant {
            content: Some("ok".to_owned()),
            tool_calls: vec![ToolCall::local(id.clone(), name.clone(), "{}".to_owned())],
            provider_replay: Some(ProviderReplay {
                source: ProviderSelection {
                    provider: ProviderId::Gateway,
                    model: ModelId::from_static("m"),
                },
                parts_json: "[]".to_owned(),
            }),
            standalone_response: false,
        },
        Message::tool_result(id, name, "0123456789", ToolStatus::Success),
    ]
}

fn notice(hook: &dyn ModelCallHook, number: u64, replaced: bool) -> Option<String> {
    let model = ModelId::from_static("m");
    let reply = ProviderCompletion {
        content: Some("done".to_owned()),
        ..ProviderCompletion::default()
    };
    let sent = conversation();
    block_on(hook.after_call(&ModelCallReport {
        call: call(number),
        model: &model,
        usage: ProviderUsage::default(),
        started_at: SystemTime::UNIX_EPOCH,
        elapsed: Duration::ZERO,
        replaced,
        sent: &sent,
        reply: &reply,
    }))
}

#[test]
fn the_component_keeps_appends_or_aborts() {
    let hook = plugin().hook(None);
    let messages = conversation();
    assert_eq!(block_on(hook.before_call(call(12), &messages)), CallMessages::Keep);
    assert_eq!(block_on(hook.before_call(call(3), &messages)), CallMessages::Abort);

    let mut expected = messages.clone();
    expected.push(Message::user("[model-call-plugin] plugin note"));
    for _ in 0..2 {
        assert_eq!(
            block_on(hook.before_call(call(2), &messages)),
            CallMessages::Replace(expected.clone())
        );
    }
    assert_eq!(
        block_on(hook.before_call(call(10), &messages)),
        CallMessages::Replace(expected)
    );
}

#[test]
fn a_failed_or_invalid_decision_stops_the_call() {
    let hook = plugin().hook(None);
    for number in [4, 5, 6, 7, 8, 9] {
        assert_eq!(
            block_on(hook.before_call(call(number), &conversation())),
            CallMessages::Abort,
            "call {number}"
        );
    }
}

#[test]
fn excerpts_are_shown_only_when_granted() {
    let messages = conversation();
    assert_eq!(
        block_on(plugin().hook(None).before_call(call(12), &messages)),
        CallMessages::Keep
    );
    let CallMessages::Replace(replaced) =
        block_on(plugin().with_excerpts().hook(None).before_call(call(12), &messages))
    else {
        panic!("the granted excerpt reaches the component");
    };
    assert_eq!(replaced.last(), Some(&Message::user("[model-call-plugin] saw excerpt")));
}

#[test]
fn notices_come_from_the_component() {
    let hook = plugin().hook(None);
    assert_eq!(
        notice(hook.as_ref(), 1, false).as_deref(),
        Some("[model-call-plugin] observed")
    );
    assert_eq!(
        notice(hook.as_ref(), 2, true).as_deref(),
        Some("[model-call-plugin] replaced")
    );
    for number in [5, 8, 11] {
        assert_eq!(notice(hook.as_ref(), number, false), None);
    }
}

#[test]
fn a_style_hook_keeps_running_ahead_of_the_plugin() {
    let files = Arc::new(MemoryFileSystem::new());
    let transcript = TranscriptFile::new(files, SessionFiles::in_directory(Path::new("/s"))).with_response_notes();
    let hook = plugin().hook(Some(Arc::new(transcript)));
    assert!(hook.typed_statuses());
    assert!(hook.cutoff_notice().is_some());
    let shown = notice(hook.as_ref(), 1, false).expect("a notice");
    assert!(shown.ends_with("; [model-call-plugin] observed"), "{shown}");
    let model = ModelId::from_static("m");
    let status = block_on(hook.after_step(&ModelStepReport {
        call: call(1),
        model: &model,
        usage: ProviderUsage::default(),
        context_window: None,
        started_at: SystemTime::UNIX_EPOCH,
        completed_at: SystemTime::UNIX_EPOCH,
    }));
    assert!(status.is_some());
}

#[test]
fn the_plugin_alone_adds_no_replay_or_status_authority() {
    let hook = plugin().hook(None);
    let messages = conversation();
    let error = ProviderError::BadRequest("refused".to_owned());
    assert!(!hook.typed_statuses());
    assert_eq!(hook.cutoff_notice(), None);
    assert_eq!(block_on(hook.rejected(call(2), &error)), None);
    assert!(hook.imported_calls(&messages).is_empty());
    assert!(hook.verified_images(&messages).is_empty());
    assert_eq!(hook.restored_messages(&messages, "note"), None);
    assert_eq!(hook.repair(&error, &messages), None);
}
