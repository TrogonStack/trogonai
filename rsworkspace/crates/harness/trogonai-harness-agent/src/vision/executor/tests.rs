use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::Stream;
use futures_executor::block_on;
use sha2::{Digest as _, Sha256};
use trogonai_harness_config::{Limit, LimitSource};
use trogonai_harness_contracts::{EventStream, ProviderError, ProviderRequest, StreamEvent};
use trogonai_harness_gateway::CallOrigin;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_images::SnapshotUnreadableError;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{FinishReason, ModelId, ProviderUsage};

use super::*;
use crate::vision::request::VisionSource;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbody";

enum Answer {
    Sends(String, ProviderUsage),
    Refuses,
}

struct Model {
    asked: Mutex<Vec<ProviderRequest>>,
    answers: Mutex<VecDeque<Answer>>,
}

impl Model {
    fn answering(answers: Vec<Answer>) -> Self {
        Self {
            asked: Mutex::new(Vec::new()),
            answers: Mutex::new(answers.into()),
        }
    }

    fn saying(answers: &[&str]) -> Self {
        Self::answering(
            answers
                .iter()
                .map(|json| Answer::Sends((*json).to_owned(), ProviderUsage::default()))
                .collect(),
        )
    }

    fn calls(&self) -> usize {
        self.asked.lock().expect("requests are recorded").len()
    }

    fn asked(&self, index: usize) -> ProviderRequest {
        self.asked.lock().expect("requests are recorded")[index].clone()
    }
}

#[async_trait]
impl StreamProvider for Model {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.asked.lock().expect("requests are recorded").push(request);
        let answer = self
            .answers
            .lock()
            .expect("answers are taken once apiece")
            .pop_front()
            .ok_or_else(|| ProviderError::Malformed("asked more often than answered".into()))?;
        let (text, usage) = match answer {
            Answer::Sends(text, usage) => (text, usage),
            Answer::Refuses => {
                return Err(ProviderError::Upstream {
                    status: 503,
                    message: "the image model is down".to_owned(),
                });
            }
        };
        let events = vec![
            Ok(StreamEvent::Content(text)),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                finish_reason: Some(FinishReason::Stop),
                usage,
                ..ProviderCompletion::default()
            }))),
        ];
        Ok(Box::pin(Replay {
            events: events.into_iter(),
        }))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

struct Replay {
    events: std::vec::IntoIter<Result<StreamEvent, ProviderError>>,
}

impl Stream for Replay {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.get_mut().events.next())
    }
}

struct Loader {
    unreadable: Vec<usize>,
    loaded: Mutex<Vec<usize>>,
}

impl Loader {
    fn reading_everything() -> Self {
        Self {
            unreadable: Vec::new(),
            loaded: Mutex::new(Vec::new()),
        }
    }

    fn refusing(unreadable: &[usize]) -> Self {
        Self {
            unreadable: unreadable.to_vec(),
            loaded: Mutex::new(Vec::new()),
        }
    }

    fn loaded(&self) -> Vec<usize> {
        self.loaded.lock().expect("loads are recorded").clone()
    }
}

impl SnapshotLoader for Loader {
    fn load(&self, attachment: &ImageAttachment) -> Result<VerifiedSnapshot, SnapshotUnreadableError> {
        self.loaded.lock().expect("loads are recorded").push(attachment.id);
        if self.unreadable.contains(&attachment.id) {
            return Err(SnapshotUnreadableError::Unreadable);
        }
        Ok(VerifiedSnapshot::verify(attachment, PNG.to_vec()).expect("bytes that match their record"))
    }
}

fn catalog(ids: &[usize]) -> Vec<ImageAttachment> {
    let digest: String = Sha256::digest(PNG).iter().map(|byte| format!("{byte:02x}")).collect();
    ids.iter()
        .map(|&id| ImageAttachment {
            id,
            path: format!("/home/someone/secret-{id}.png"),
            media_type: "image/png".to_owned(),
            snapshot_path: Some(format!("/tmp/snapshots/image-{id}.bin")),
            snapshot_sha256: Some(digest.clone()),
        })
        .collect()
}

fn looking_at(ids: &[usize]) -> VisionRequest {
    VisionRequest {
        source: VisionSource::ImageIds(ids.to_vec()),
        focus: "read every legible word".to_owned(),
    }
}

fn evidence_for(ids: &[usize]) -> String {
    let records: Vec<String> = ids
            .iter()
            .map(|id| {
                format!(
                    "{{\"image_id\":{id},\"status\":\"ok\",\"summary\":\"page {id}\",\"visible_text\":[\"hello\"],\"details\":[]}}"
                )
            })
            .collect();
    format!("{{\"images\":[{}]}}", records.join(","))
}

struct Turn {
    clock: Arc<FixedClock>,
    cancel: CancelToken,
}

impl Turn {
    fn new() -> Self {
        let clock = Arc::new(FixedClock::new());
        clock.advance(Duration::from_millis(1_700_000_000_000));
        Self {
            clock,
            cancel: CancelToken::new(),
        }
    }

    fn accounting(&mut self) -> TurnAccounting<'_> {
        TurnAccounting {
            clock: self.clock.as_ref(),
            origin: CallOrigin::default(),
            cancel: &self.cancel,
            observation: None,
            telemetry: None,
            network: None,
        }
    }
}

fn runtime<'a>(loader: &'a Loader, tracer: &'a Tracer, budget_bytes: usize) -> VisionRuntime<'a> {
    VisionRuntime {
        loader,
        tracer,
        trace_context: TraceContext::new(),
        output_limit: Resolved {
            limit: Limit::Bytes(budget_bytes),
            source: LimitSource::CompiledDefault,
        },
    }
}

fn run(
    model: &Model,
    request: &VisionRequest,
    images: &[ImageAttachment],
    loader: &Loader,
) -> Result<ToolExecutionResult, VisionAbortedError> {
    let tracer = Tracer::disabled();
    let runtime = runtime(loader, &tracer, 4096);
    let mut turn = Turn::new();
    block_on(execute_request(
        model,
        request,
        images,
        &runtime,
        &mut turn.accounting(),
    ))
}

#[test]
fn every_requested_image_comes_back_with_a_verdict() {
    let model = Model::saying(&[&evidence_for(&[1, 2])]);
    let loader = Loader::reading_everything();

    let result = run(&model, &looking_at(&[1, 2]), &catalog(&[1, 2]), &loader).expect("a call nobody stopped");

    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(result.status_detail, None);
    assert!(result.model_output.contains("\"image_id\":1"));
    assert!(result.model_output.contains("\"image_id\":2"));
    assert_eq!(loader.loaded(), vec![1, 2]);
    assert_eq!(model.calls(), 1);
}

#[test]
fn an_image_the_provider_said_nothing_about_is_still_answered_for() {
    let model = Model::saying(&[&evidence_for(&[1])]);
    let loader = Loader::reading_everything();

    let result = run(&model, &looking_at(&[1, 2]), &catalog(&[1, 2]), &loader).expect("a call nobody stopped");

    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert!(result.model_output.contains("missing_provider_record"));
}

#[test]
fn an_image_that_could_not_be_read_is_reported_without_naming_its_path() {
    let model = Model::saying(&[&evidence_for(&[2])]);
    let loader = Loader::refusing(&[1]);

    let result = run(&model, &looking_at(&[1, 2]), &catalog(&[1, 2]), &loader).expect("a call nobody stopped");

    assert!(result.model_output.contains("image_unavailable"));
    assert!(
        !result.model_output.contains("secret-1"),
        "an image is named by its id, never by where it came from"
    );
    assert_eq!(
        model.asked(0).images.for_message(1).len(),
        1,
        "an image nobody could read is not sent"
    );
}

#[test]
fn a_batch_the_provider_never_answered_leaves_the_person_something_to_do() {
    let model = Model::answering(vec![Answer::Refuses]);
    let loader = Loader::reading_everything();

    let result = run(&model, &looking_at(&[1]), &catalog(&[1]), &loader).expect("a call nobody stopped");

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert_eq!(result.status_detail.as_deref(), Some("Vision is unavailable right now"));
    assert_eq!(result.system_notice.as_deref(), Some(OUTAGE_SYSTEM_NOTICE));
    assert_eq!(
        result.interactive_notice.map(|notice| notice.body),
        Some(OUTAGE_TIP.to_owned())
    );
    assert_eq!(model.calls(), 1, "an outage is the provider's final word");
}

#[test]
fn an_answer_that_is_not_a_vision_result_is_asked_for_once_more() {
    let model = Model::saying(&["sorry, I cannot help with that", &evidence_for(&[1])]);
    let loader = Loader::reading_everything();

    let result = run(&model, &looking_at(&[1]), &catalog(&[1]), &loader).expect("a call nobody stopped");

    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(model.calls(), 2);
    assert_eq!(
        loader.loaded(),
        vec![1],
        "a retry sends what was already verified rather than reopening it"
    );
}

#[test]
fn an_answer_that_stays_invalid_after_the_retry_is_final() {
    let model = Model::saying(&["nope", "still nope"]);
    let loader = Loader::reading_everything();

    let result = run(&model, &looking_at(&[1]), &catalog(&[1]), &loader).expect("a call nobody stopped");

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert_eq!(
        result.status_detail.as_deref(),
        Some("provider response stayed invalid after one retry")
    );
    assert_eq!(model.calls(), 2);
    assert_eq!(result.system_notice, None, "a provider that answered is not an outage");
}

#[test]
fn an_answer_about_an_image_this_batch_did_not_ask_about_is_not_trusted() {
    let elsewhere = evidence_for(&[7]);
    let model = Model::saying(&[&elsewhere, &elsewhere]);
    let loader = Loader::reading_everything();

    let result = run(&model, &looking_at(&[1]), &catalog(&[1]), &loader).expect("a call nobody stopped");

    assert_eq!(
        result.status_detail.as_deref(),
        Some("provider response stayed invalid after one retry")
    );
    assert!(!result.model_output.contains("\"image_id\":7"));
}

#[test]
fn an_answer_over_the_budget_is_not_asked_for_again() {
    let model = Model::saying(&[&evidence_for(&[1])]);
    let loader = Loader::reading_everything();
    let tracer = Tracer::disabled();
    let runtime = runtime(&loader, &tracer, 16);
    let mut turn = Turn::new();

    let result = block_on(execute_request(
        &model,
        &looking_at(&[1]),
        &catalog(&[1]),
        &runtime,
        &mut turn.accounting(),
    ))
    .expect("a call nobody stopped");

    assert_eq!(
        result.status_detail.as_deref(),
        Some("response exceeded the configured output budget")
    );
    assert_eq!(model.calls(), 1);
}

#[test]
fn more_images_than_a_batch_holds_are_asked_about_in_more_than_one_call() {
    let ids: Vec<usize> = (1..=9).collect();
    let first: Vec<usize> = ids[..8].to_vec();
    let model = Model::saying(&[&evidence_for(&first), &evidence_for(&[9])]);
    let loader = Loader::reading_everything();

    let result = run(&model, &looking_at(&ids), &catalog(&ids), &loader).expect("a call nobody stopped");

    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(model.calls(), 2);
    assert_eq!(model.asked(0).images.for_message(1).len(), 8);
    assert_eq!(model.asked(1).images.for_message(1).len(), 1);
}

#[test]
fn images_nobody_could_read_and_a_provider_outage_are_told_apart() {
    let model = Model::answering(vec![Answer::Refuses]);
    let loader = Loader::refusing(&[1]);

    let result = run(&model, &looking_at(&[1, 2]), &catalog(&[1, 2]), &loader).expect("a call nobody stopped");

    assert_eq!(
        result.status_detail.as_deref(),
        Some("some images were unavailable and the remaining Vision requests failed")
    );
    assert_eq!(
        result.system_notice, None,
        "one image nobody could read is not a Vision outage"
    );
}

#[test]
fn a_batch_nobody_could_read_at_all_never_reaches_the_provider() {
    let model = Model::saying(&[]);
    let loader = Loader::refusing(&[1, 2]);

    let result = run(&model, &looking_at(&[1, 2]), &catalog(&[1, 2]), &loader).expect("a call nobody stopped");

    assert_eq!(model.calls(), 0);
    assert_eq!(
        result.status_detail.as_deref(),
        Some("requested images were unavailable or failed verification")
    );
}

#[test]
fn a_request_that_names_paths_is_refused_before_any_image_is_touched() {
    let model = Model::saying(&[]);
    let loader = Loader::reading_everything();
    let request = VisionRequest {
        source: VisionSource::Paths(vec!["/home/someone/secret.png".to_owned()]),
        focus: "read every legible word".to_owned(),
    };

    let result = run(&model, &request, &catalog(&[1]), &loader).expect("a call nobody stopped");

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert_eq!(
        result.model_output,
        "Vision request rejected before image access: InvalidVisionRequest. Send focus and exactly one of paths or image_ids, each a list."
    );
    assert!(loader.loaded().is_empty());
    assert_eq!(model.calls(), 0);
}

#[test]
fn arguments_that_are_not_a_vision_request_are_refused_by_name() {
    let model = Model::saying(&[]);
    let loader = Loader::reading_everything();
    let tracer = Tracer::disabled();
    let runtime = runtime(&loader, &tracer, 4096);
    let mut turn = Turn::new();

    let result = block_on(execute(
        &model,
        "not json at all",
        &catalog(&[1]),
        &runtime,
        &mut turn.accounting(),
    ))
    .expect("a call nobody stopped");

    assert_eq!(
        result.model_output,
        "Vision request rejected before image access: InvalidVisionJson. Send focus and exactly one of paths or image_ids, each a list."
    );
}

#[test]
fn invalid_native_vision_arguments_explain_the_correction_without_image_access() {
    let model = Model::saying(&[]);
    let loader = Loader::reading_everything();
    let tracer = Tracer::disabled();
    let runtime = runtime(&loader, &tracer, 4096);
    let mut turn = Turn::new();
    for (arguments, advice) in [
        ("not json at all", "Send focus"),
        (r#"{"image_ids":[1],"focus":""}"#, "Say what to look for"),
        (
            r#"{"image_ids":[1],"paths":["private.png"],"focus":"private focus"}"#,
            "Send focus",
        ),
    ] {
        let result = block_on(execute(
            &model,
            arguments,
            &catalog(&[1]),
            &runtime,
            &mut turn.accounting(),
        ))
        .expect("an invalid request returns a corrective result");
        assert_eq!(result.status, ToolExecutionStatus::Failure);
        assert!(result.model_output.contains(advice), "{}", result.model_output);
        assert!(!result.model_output.contains("private.png"));
        assert!(!result.model_output.contains("private focus"));
    }
    assert!(loader.loaded().is_empty());
    assert_eq!(model.calls(), 0);
}

#[test]
fn an_image_the_turn_never_authorized_is_refused_by_name() {
    let model = Model::saying(&[]);
    let loader = Loader::reading_everything();

    let result = run(&model, &looking_at(&[4]), &catalog(&[1]), &loader).expect("a call nobody stopped");

    assert_eq!(
        result.model_output,
        "Vision request rejected before image access: UnauthorizedImageId"
    );
    assert!(loader.loaded().is_empty());
}

#[test]
fn a_caller_that_stopped_is_not_handed_a_partial_answer() {
    let model = Model::saying(&[&evidence_for(&[1])]);
    let loader = Loader::reading_everything();
    let tracer = Tracer::disabled();
    let runtime = runtime(&loader, &tracer, 4096);
    let mut turn = Turn::new();
    turn.cancel.cancel();

    let stopped = block_on(execute_request(
        &model,
        &looking_at(&[1]),
        &catalog(&[1]),
        &runtime,
        &mut turn.accounting(),
    ));

    assert_eq!(stopped.err(), Some(VisionAbortedError::Cancelled));
    assert_eq!(model.calls(), 0);
    assert!(loader.loaded().is_empty());
}

#[test]
fn what_every_batch_spent_is_added_up() {
    let ids: Vec<usize> = (1..=9).collect();
    let first: Vec<usize> = ids[..8].to_vec();
    let model = Model::answering(vec![
        Answer::Sends(
            evidence_for(&first),
            ProviderUsage {
                input_tokens: Some(400),
                output_tokens: Some(30),
                ..ProviderUsage::default()
            },
        ),
        Answer::Sends(
            evidence_for(&[9]),
            ProviderUsage {
                input_tokens: Some(50),
                output_tokens: Some(7),
                ..ProviderUsage::default()
            },
        ),
    ]);
    let loader = Loader::reading_everything();

    let result = run(&model, &looking_at(&ids), &catalog(&ids), &loader).expect("a call nobody stopped");

    assert_eq!(
        result.inner_usage,
        Some(ToolUsage {
            input_tokens: 450,
            output_tokens: 37,
            web_search_requests: 0,
        })
    );
}

#[test]
fn a_turn_that_spent_nothing_reports_nothing() {
    let model = Model::saying(&[&evidence_for(&[1])]);
    let loader = Loader::reading_everything();

    let result = run(&model, &looking_at(&[1]), &catalog(&[1]), &loader).expect("a call nobody stopped");

    assert_eq!(result.inner_usage, None);
}

#[test]
fn the_model_is_told_what_to_look_for_and_which_images_are_which() {
    let model = Model::saying(&[&evidence_for(&[1, 2])]);
    let loader = Loader::reading_everything();

    run(&model, &looking_at(&[1, 2]), &catalog(&[1, 2]), &loader).expect("a call nobody stopped");

    let asked = model.asked(0);
    let trogonai_harness_types::chat::Message::User { content, .. } = &asked.messages[1] else {
        panic!("the prompt is the user message");
    };
    assert_eq!(
        content,
        "Focus:\nread every legible word\n\nRequested images:\n\
             - image_id=1 media_type=image/png\n\
             - image_id=2 media_type=image/png\n"
    );
    assert!(
        !content.contains("secret-1"),
        "the prompt names an image by its id, never by where it came from"
    );
}

#[test]
fn evidence_the_provider_gave_survives_the_round_trip() {
    let model = Model::saying(&[&evidence_for(&[1])]);
    let loader = Loader::reading_everything();

    let result = run(&model, &looking_at(&[1]), &catalog(&[1]), &loader).expect("a call nobody stopped");

    let merged: serde_json::Value = serde_json::from_str(&result.model_output).expect("the output reads back as json");
    assert_eq!(merged["images"][0]["summary"], "page 1");
    assert_eq!(merged["images"][0]["visible_text"][0], "hello");
}
