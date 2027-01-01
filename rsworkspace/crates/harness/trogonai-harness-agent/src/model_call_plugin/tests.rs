use std::num::{NonZeroU32, NonZeroU64};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures_executor::block_on;
use trogonai_harness_host::model_call_plugin::ModelCallPluginError;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{ModelId, ProviderUsage, StepId, ToolCall, ToolName, ToolStatus};

use super::*;

struct Scripted {
    decision: Result<CallDecision, ModelCallPluginError>,
    notice: Option<String>,
    seen: Mutex<Vec<BeforeCall>>,
}

#[async_trait(?Send)]
impl ModelCallConnector for Scripted {
    async fn before_call(&self, input: BeforeCall) -> Result<CallDecision, ModelCallPluginError> {
        input.check()?;
        self.seen.lock().expect("unpoisoned").push(input);
        self.decision.clone()
    }

    async fn after_call(&self, _input: AfterCall) -> Result<Option<String>, ModelCallPluginError> {
        Ok(self.notice.clone())
    }
}

fn scripted(decision: Result<CallDecision, ModelCallPluginError>, notice: Option<&str>) -> Arc<Scripted> {
    Arc::new(Scripted {
        decision,
        notice: notice.map(str::to_owned),
        seen: Mutex::new(Vec::new()),
    })
}

fn call() -> ModelCallIndex {
    ModelCallIndex {
        turn: NonZeroU64::MIN,
        step: StepId::new(1),
        call: NonZeroU64::MIN,
        attempt: NonZeroU32::MIN,
    }
}

fn conversation() -> Vec<Message> {
    let id = ToolCallId::new("c-1").expect("fixed id");
    let name = ToolName::from_static("bash");
    vec![
        Message::system("sys"),
        Message::user("hello"),
        Message::assistant(
            Some("ok".to_owned()),
            vec![ToolCall::local(id.clone(), name.clone(), "{}".to_owned())],
        ),
        Message::tool_result(id, name, "0123456789", ToolStatus::Success),
        Message::permission_feedback("yes"),
    ]
}

fn notice(hook: &dyn ModelCallHook) -> Option<String> {
    let model = ModelId::from_static("m");
    let reply = ProviderCompletion::default();
    block_on(hook.after_call(&ModelCallReport {
        call: call(),
        model: &model,
        usage: ProviderUsage::default(),
        started_at: SystemTime::UNIX_EPOCH,
        elapsed: Duration::ZERO,
        replaced: false,
        sent: &[],
        reply: &reply,
    }))
}

#[test]
fn the_plugin_is_shown_the_outline_and_no_text_by_default() {
    let connector = scripted(Ok(CallDecision::Keep), None);
    let hook = ModelCallPlugin::new(connector.clone()).hook(None);
    assert_eq!(block_on(hook.before_call(call(), &conversation())), CallMessages::Keep);
    let seen = connector.seen.lock().expect("unpoisoned");
    assert_eq!(
        seen[0].shape,
        ConversationShape {
            messages: 5,
            user_messages: 1,
            assistant_messages: 1,
            tool_results: 1,
            tool_calls: 1,
            text_bytes: 23,
        }
    );
    assert!(seen[0].excerpts.is_empty());
}

#[test]
fn granted_excerpts_withhold_instructions_and_feedback_and_stay_bounded() {
    let connector = scripted(Ok(CallDecision::Keep), None);
    let hook = ModelCallPlugin::new(connector.clone()).with_excerpts().hook(None);
    assert_eq!(block_on(hook.before_call(call(), &conversation())), CallMessages::Keep);
    let excerpt = |role, text: &str| Excerpt {
        role,
        text: text.to_owned(),
    };
    assert_eq!(
        connector.seen.lock().expect("unpoisoned")[0].excerpts,
        [
            excerpt(ExcerptRole::User, "hello"),
            excerpt(ExcerptRole::Assistant, "ok"),
            excerpt(ExcerptRole::ToolResult, "0123456789"),
        ]
    );
    let long = vec![Message::user(format!("a{}", "é".repeat(MAX_EXCERPT_BYTES))); MAX_EXCERPTS + 2];
    let taken = excerpts(&long);
    assert_eq!(taken.len(), MAX_EXCERPTS);
    assert!(taken.iter().all(|excerpt| excerpt.text.len() == MAX_EXCERPT_BYTES - 1));
}

#[test]
fn appending_leaves_every_message_as_it_was() {
    let hook = ModelCallPlugin::new(scripted(Ok(CallDecision::Append("note".to_owned())), None)).hook(None);
    let messages = conversation();
    let mut expected = messages.clone();
    expected.push(Message::user("[model-call-plugin] note"));
    assert_eq!(
        block_on(hook.before_call(call(), &messages)),
        CallMessages::Replace(expected)
    );
}

#[test]
fn failures_and_refused_text_stop_the_call() {
    for decision in [
        Ok(CallDecision::Abort),
        Ok(CallDecision::Append("bad\u{1b}".to_owned())),
        Err(ModelCallPluginError::Unavailable),
    ] {
        let hook = ModelCallPlugin::new(scripted(decision, Some("two\nlines"))).hook(None);
        assert_eq!(block_on(hook.before_call(call(), &conversation())), CallMessages::Abort);
        assert_eq!(notice(hook.as_ref()), None);
    }
}

struct Inner(CallMessages);

#[async_trait(?Send)]
impl ModelCallHook for Inner {
    async fn before_call(&self, _call: ModelCallIndex, _assembled: &[Message]) -> CallMessages {
        self.0.clone()
    }

    async fn after_call(&self, _report: &ModelCallReport<'_>) -> Option<String> {
        Some("inner".to_owned())
    }
}

#[test]
fn an_inner_hook_runs_first() {
    let connector = scripted(Ok(CallDecision::Append("note".to_owned())), Some("seen"));
    let replaced = vec![Message::user("edited")];
    let hook = ModelCallPlugin::new(connector.clone()).hook(Some(Arc::new(Inner(CallMessages::Replace(replaced)))));
    assert_eq!(
        block_on(hook.before_call(call(), &conversation())),
        CallMessages::Replace(vec![Message::user("edited"), Message::user("[model-call-plugin] note")])
    );
    assert_eq!(
        notice(hook.as_ref()).as_deref(),
        Some("inner; [model-call-plugin] seen")
    );

    let stopped = ModelCallPlugin::new(connector.clone()).hook(Some(Arc::new(Inner(CallMessages::Abort))));
    assert_eq!(
        block_on(stopped.before_call(call(), &conversation())),
        CallMessages::Abort
    );
    assert_eq!(connector.seen.lock().expect("unpoisoned").len(), 1);
}

#[test]
fn a_child_hook_withholds_excerpts_and_does_not_run_a_parent_hook() {
    let connector = scripted(Ok(CallDecision::Keep), None);
    let plugin = ModelCallPlugin::new(connector.clone()).with_excerpts();
    let parent = plugin
        .clone()
        .hook(Some(Arc::new(Inner(CallMessages::Replace(vec![Message::user(
            "parent edited",
        )])))));
    assert_eq!(
        block_on(parent.before_call(call(), &conversation())),
        CallMessages::Replace(vec![Message::user("parent edited")])
    );
    assert!(!connector.seen.lock().expect("unpoisoned")[0].excerpts.is_empty());

    let child = plugin.child_hook();
    assert_eq!(block_on(child.before_call(call(), &conversation())), CallMessages::Keep);
    let seen = connector.seen.lock().expect("unpoisoned");
    assert_eq!(seen.len(), 2);
    assert!(seen[1].excerpts.is_empty());
}

#[test]
fn a_plugin_hook_child_hook_is_outline_only_and_drops_the_parent_hook() {
    let connector = scripted(Ok(CallDecision::Keep), None);
    let plugin = ModelCallPlugin::new(connector.clone()).with_excerpts();
    let parent = plugin.hook(Some(Arc::new(Inner(CallMessages::Abort))));
    let child = parent.child_hook().expect("the plugin offers a child hook");
    assert_eq!(block_on(child.before_call(call(), &conversation())), CallMessages::Keep);
    let seen = connector.seen.lock().expect("unpoisoned");
    assert_eq!(seen.len(), 1);
    assert!(seen[0].excerpts.is_empty());
}

#[test]
fn a_plain_hook_offers_no_child_hook() {
    assert!(Inner(CallMessages::Keep).child_hook().is_none());
}
