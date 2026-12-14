use super::*;
use crate::model_call_hook::{
    AdoptedTranscript, AdoptedTranscripts, CallMessages, ModelCallHook, ModelCallIndex, TranscriptAdoptionError,
};

const NOTE: &str = "the rewritten history was refused";

#[derive(Clone, Copy)]
enum Replacement {
    /// A new rewrite of whatever the call was shown.
    Fresh,
    /// The first call rewrites history; later calls send the accepted copy the session kept.
    CarryAccepted,
}

/// A hook that remembers each refusal it was told about.
struct Editing {
    replacement: Replacement,
    asked: Mutex<Vec<ModelCallIndex>>,
    refused: Mutex<Vec<ModelCallIndex>>,
}

impl Editing {
    fn new(replacement: Replacement) -> Arc<Self> {
        Arc::new(Self {
            replacement,
            asked: Mutex::new(Vec::new()),
            refused: Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> Vec<ModelCallIndex> {
        self.asked.lock().expect("nothing else holds this").clone()
    }

    fn refused(&self) -> Vec<ModelCallIndex> {
        self.refused.lock().expect("nothing else holds this").clone()
    }
}

fn marked(call: ModelCallIndex, assembled: &[Message]) -> Vec<Message> {
    let mut messages = vec![Message::system(format!("hook marker {}", call.call))];
    messages.extend(assembled.iter().cloned());
    messages
}

#[async_trait(?Send)]
impl ModelCallHook for Editing {
    async fn before_call(&self, call: ModelCallIndex, assembled: &[Message]) -> CallMessages {
        self.asked.lock().expect("nothing else holds this").push(call);
        match self.replacement {
            Replacement::Fresh => CallMessages::Replace(marked(call, assembled)),
            Replacement::CarryAccepted if call.call.get() == 1 => CallMessages::Replace(marked(call, assembled)),
            Replacement::CarryAccepted => CallMessages::Replace(assembled.to_vec()),
        }
    }

    async fn rejected(&self, call: ModelCallIndex, _error: &ProviderError) -> Option<String> {
        self.refused.lock().expect("nothing else holds this").push(call);
        Some(NOTE.to_owned())
    }
}

/// A session that keeps every accepted replacement so the next call starts from it.
#[derive(Default)]
struct Keeping {
    latest: Mutex<Option<AdoptedTranscript>>,
}

#[async_trait(?Send)]
impl AdoptedTranscripts for Keeping {
    async fn latest(&self) -> Option<AdoptedTranscript> {
        self.latest.lock().expect("nothing else holds this").clone()
    }

    async fn adopt(&self, transcript: &AdoptedTranscript) -> Result<(), TranscriptAdoptionError> {
        *self.latest.lock().expect("nothing else holds this") = Some(transcript.clone());
        Ok(())
    }
}

fn hooked(hook: &Arc<Editing>) -> Rig {
    let mut rig = Rig::new();
    rig.model_call = Some(hook.clone());
    rig
}

fn keeping(hook: &Arc<Editing>) -> Rig {
    let mut rig = hooked(hook);
    rig.adoptions = Some(Arc::new(Keeping::default()));
    rig
}

fn looking() -> ProviderCompletion {
    ProviderCompletion {
        tool_calls: vec![crate::tool_batch::tests::call("q-call", "peek_file")],
        ..answering(Some("looking first"), FinishReason::ToolCalls)
    }
}

fn refused() -> ProviderError {
    ProviderError::BadRequest("messages failed validation".to_owned())
}

fn unavailable() -> ProviderError {
    ProviderError::Upstream {
        status: 503,
        message: "try again".to_owned(),
    }
}

#[test]
fn a_refusal_of_a_carried_accepted_replacement_does_not_restore_or_ask_again() {
    let hook = Editing::new(Replacement::CarryAccepted);
    let rig = keeping(&hook);
    let provider = Answering::scripted(vec![Ok(looking()), Err(refused())]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("a refusal is an ending, not a failure");

    let requests = provider.requests();
    assert_eq!(requests.len(), 2, "a carried accepted replacement was asked again");
    assert!(sent(&requests[0]).contains("hook marker 1"));
    assert!(sent(&requests[1]).contains("hook marker 1"));
    assert!(!sent(&requests[1]).contains(NOTE));
    assert!(
        hook.refused().is_empty(),
        "the hook was told a carried replacement was refused"
    );
    assert_eq!(hook.asked().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}

#[test]
fn a_fresh_replacement_the_provider_refuses_is_asked_once_more_from_the_last_accepted_messages() {
    let hook = Editing::new(Replacement::Fresh);
    let rig = keeping(&hook);
    let provider = Answering::scripted(vec![
        Ok(looking()),
        Err(refused()),
        Ok(answering(Some("done"), FinishReason::Stop)),
    ]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(sent(&requests[1]).contains("hook marker 2"));
    let restored = sent(&requests[2]);
    assert!(restored.contains("hook marker 1"), "{restored}");
    assert!(!restored.contains("hook marker 2"), "{restored}");
    assert_eq!(restored.matches(NOTE).count(), 1, "{restored}");
    assert!(restored.contains("q-call"), "{restored}");
    assert_eq!(hook.refused().len(), 1);
    assert_eq!(
        hook.asked().len(),
        2,
        "the restored call was offered for replacing again"
    );
    assert_eq!(
        requests[2]
            .messages
            .iter()
            .filter(|message| matches!(message, Message::ToolResult { .. }))
            .count(),
        1,
        "the tool ran again after the restore"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_retryable_refusal_of_a_fresh_replacement_asks_the_same_messages_again() {
    let hook = Editing::new(Replacement::Fresh);
    let rig = keeping(&hook);
    let provider = Answering::scripted(vec![
        Ok(looking()),
        Err(unavailable()),
        Ok(answering(Some("done"), FinishReason::Stop)),
    ]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(sent(&requests[1]).contains("hook marker"));
    assert!(sent(&requests[2]).contains("hook marker"));
    assert!(!sent(&requests[2]).contains(NOTE));
    assert!(hook.refused().is_empty());
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_retryable_refusal_of_a_carried_replacement_retries_without_restoring() {
    let hook = Editing::new(Replacement::CarryAccepted);
    let rig = keeping(&hook);
    let provider = Answering::scripted(vec![
        Ok(looking()),
        Err(unavailable()),
        Ok(answering(Some("done"), FinishReason::Stop)),
    ]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(sent(&requests[1]).contains("hook marker 1"));
    assert!(sent(&requests[2]).contains("hook marker 1"));
    assert!(!sent(&requests[2]).contains(NOTE));
    assert!(hook.refused().is_empty());
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn the_call_after_a_restored_edit_keeps_the_accepted_history_and_the_note_once() {
    let hook = Editing::new(Replacement::Fresh);
    let rig = keeping(&hook);
    let provider = Answering::scripted(vec![
        Ok(looking()),
        Err(refused()),
        Ok(ProviderCompletion {
            tool_calls: vec![crate::tool_batch::tests::call("after-restore", "peek_file")],
            ..answering(Some("looking again"), FinishReason::ToolCalls)
        }),
        Ok(answering(Some("done"), FinishReason::Stop)),
    ]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    let restored = sent(&requests[2]);
    assert!(restored.contains("hook marker 1"), "{restored}");
    assert_eq!(restored.matches(NOTE).count(), 1, "{restored}");
    let next = sent(&requests[3]);
    assert!(next.contains("hook marker"), "{next}");
    assert_eq!(next.matches(NOTE).count(), 1, "{next}");
    assert!(next.contains("q-call"), "{next}");
    assert!(next.contains("after-restore"), "{next}");
    assert_eq!(hook.refused().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

struct Repairing;
#[async_trait(?Send)]
impl ModelCallHook for Repairing {
    async fn before_call(&self, call: ModelCallIndex, assembled: &[Message]) -> CallMessages {
        if call.call.get() == 1 {
            CallMessages::Replace(marked(call, assembled))
        } else {
            CallMessages::Keep
        }
    }

    fn repair(&self, _error: &ProviderError, sent: &[Message]) -> Option<Vec<Message>> {
        let mut messages = sent.to_vec();
        messages.push(Message::user("repaired the accepted transcript"));
        Some(messages)
    }
}

#[test]
fn model_call_repair_survives_transport_retry_and_is_adopted_only_on_success() {
    let mut rig = Rig::new();
    let kept = Arc::new(Keeping::default());
    rig.adoptions = Some(kept.clone());
    rig.model_call = Some(Arc::new(Repairing));
    let provider = Answering::scripted(vec![
        Ok(looking()),
        Err(refused()),
        Err(unavailable()),
        Ok(answering(Some("done"), FinishReason::Stop)),
    ]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();
    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    assert!(!sent(&requests[1]).contains("repaired"));
    for request in &requests[2..] {
        assert_eq!(sent(request).matches("repaired the accepted transcript").count(), 1);
        assert_eq!(
            request
                .messages
                .iter()
                .filter(|m| matches!(m, Message::ToolResult { .. }))
                .count(),
            1
        );
    }
    let kept = kept.latest.lock().unwrap();
    let adopted = kept.as_ref().expect("the repair was accepted");
    assert!(
        adopted
            .messages
            .contains(&Message::user("repaired the accepted transcript"))
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn model_call_repair_cannot_loop_on_a_second_bad_request() {
    let mut rig = Rig::new();
    rig.adoptions = Some(Arc::new(Keeping::default()));
    rig.model_call = Some(Arc::new(Repairing));
    let provider = Answering::scripted(vec![Ok(looking()), Err(refused()), Err(refused())]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();
    assert_eq!(provider.requests().len(), 3);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}
