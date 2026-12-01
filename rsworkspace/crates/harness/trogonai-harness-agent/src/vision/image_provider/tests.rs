use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::Stream;
use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::EventStream;
use trogonai_harness_gateway::CallOrigin;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{FinishReason, ProviderUsage};

use super::*;
use sha2::{Digest as _, Sha256};
use trogonai_harness_telemetry::{CapturingTelemetrySink, ModelPurpose as TelemetryModelPurpose, TelemetryRecord};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbody";

enum Answer {
    Sends(Vec<&'static str>, Box<ProviderCompletion>),
    Refuses(ProviderError),
}

struct Model {
    asked: Mutex<Option<ProviderRequest>>,
    answer: Mutex<Option<Answer>>,
    cancels_when_done: Option<CancelToken>,
}

impl Model {
    fn answering(answer: Answer) -> Self {
        Self {
            asked: Mutex::new(None),
            answer: Mutex::new(Some(answer)),
            cancels_when_done: None,
        }
    }

    fn saying(chunks: Vec<&'static str>) -> Self {
        Self::answering(sends(chunks, finished(None)))
    }

    fn asked(&self) -> ProviderRequest {
        self.asked
            .lock()
            .expect("the request is recorded once")
            .clone()
            .expect("the model was asked")
    }
}

#[async_trait]
impl StreamProvider for Model {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        *self.asked.lock().expect("the request is recorded once") = Some(request);
        let answer = self
            .answer
            .lock()
            .expect("the answer is taken once")
            .take()
            .ok_or_else(|| ProviderError::Malformed("asked twice".into()))?;
        let (chunks, completion) = match answer {
            Answer::Sends(chunks, completion) => (chunks, *completion),
            Answer::Refuses(error) => return Err(error),
        };
        let mut events: Vec<Result<StreamEvent, ProviderError>> = chunks
            .into_iter()
            .map(|chunk| Ok(StreamEvent::Content(chunk.to_owned())))
            .collect();
        events.push(Ok(StreamEvent::Finished(Box::new(completion))));
        Ok(Box::pin(Replay {
            events: events.into_iter(),
            cancel_when_dropped: self.cancels_when_done.clone(),
        }))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

struct Replay {
    events: std::vec::IntoIter<Result<StreamEvent, ProviderError>>,
    cancel_when_dropped: Option<CancelToken>,
}

impl Stream for Replay {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.get_mut().events.next())
    }
}

impl Drop for Replay {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel_when_dropped {
            cancel.cancel();
        }
    }
}

fn sends(chunks: Vec<&'static str>, completion: ProviderCompletion) -> Answer {
    Answer::Sends(chunks, Box::new(completion))
}

fn finished(content: Option<&str>) -> ProviderCompletion {
    ProviderCompletion {
        content: content.map(str::to_owned),
        finish_reason: Some(FinishReason::Stop),
        ..ProviderCompletion::default()
    }
}

fn snapshot() -> VerifiedSnapshot {
    let attachment = ImageAttachment {
        id: 1,
        path: "/tmp/shot-1.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("/tmp/snapshots/image-1.bin".to_owned()),
        snapshot_sha256: Some(Sha256::digest(PNG).iter().map(|byte| format!("{byte:02x}")).collect()),
    };
    VerifiedSnapshot::verify(&attachment, PNG.to_vec()).expect("bytes that match their record")
}

fn asking(answer_limit_bytes: usize) -> ImageInspection {
    ImageInspection {
        system_prompt: "describe what you see".to_owned(),
        user_prompt: "what is in this picture?".to_owned(),
        images: vec![snapshot()],
        response_format: StructuredResponseFormat {
            name: "trogonai_vision_evidence".to_owned(),
            description: "evidence".to_owned(),
            schema: json!({ "type": "object" }),
        },
        answer_limit_bytes,
    }
}

struct Accounting {
    clock: Arc<FixedClock>,
}

impl Accounting {
    fn new() -> Self {
        let clock = Arc::new(FixedClock::new());
        clock.advance(Duration::from_millis(1_700_000_000_000));
        Self { clock }
    }

    fn step<'a>(&'a mut self, cancel: &'a CancelToken) -> GatewayStep<'a> {
        GatewayStep {
            clock: self.clock.as_ref(),
            model: "anthropic/claude-opus-5",
            origin: CallOrigin::default(),
            cancel,
            interrupt: None,
            purpose: ModelPurpose::Agent,
            observation: None,
            network: None,
            attempt: std::num::NonZeroU32::MIN,
            telemetry: None,
        }
    }
}

struct Counting(std::sync::atomic::AtomicU8);

impl trogonai_harness_host::Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        for byte in bytes {
            *byte = self
                .0
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                .wrapping_add(1);
        }
    }
}

#[test]
fn an_inspection_inside_a_turn_is_reported_as_a_vision_request_to_its_own_model() {
    let model = Model::saying(vec!["a cat"]);
    let mut accounting = Accounting::new();
    let cancel = CancelToken::new();
    let sink = Arc::new(CapturingTelemetrySink::new());
    let session = crate::turn_telemetry::SessionTelemetry::new(
        sink.clone(),
        Arc::new(Counting(std::sync::atomic::AtomicU8::new(0))),
        accounting.clock.clone(),
    );
    let turn = session.turn(std::num::NonZeroU64::MIN, None);
    let mut step = accounting.step(&cancel);
    step.telemetry = Some(crate::turn_telemetry::ModelCallTelemetry::agent(&turn));

    block_on(inspect(&model, asking(64), step)).expect("a model that answered");

    let records = sink.records();
    let [TelemetryRecord::ModelCall(call)] = records.as_slice() else {
        panic!("one model request: {records:?}");
    };
    assert_eq!(call.purpose, TelemetryModelPurpose::Vision);
    assert_eq!(call.requested_model, IMAGE_MODEL);
    assert_eq!(call.span.parent, Some(turn.span().span_id));
}

#[test]
fn an_inspection_asks_one_model_for_one_answer_and_offers_it_no_tools() {
    let model = Model::saying(vec!["a cat"]);
    let mut accounting = Accounting::new();
    let cancel = CancelToken::new();

    block_on(inspect(&model, asking(64), accounting.step(&cancel))).expect("a model that answered");

    let asked = model.asked();
    assert_eq!(asked.model.as_str(), IMAGE_MODEL);
    assert!(asked.tools.is_empty());
    assert_eq!(asked.tool_choice, ToolChoice::None);
    assert_eq!(asked.options.retries, AttemptOwner::Transport);
    assert_eq!(
        asked.options.response_format.map(|format| format.name),
        Some("trogonai_vision_evidence".to_owned())
    );
    assert_eq!(asked.images.for_message(1), &[snapshot()]);
    assert_eq!(asked.messages.len(), 2);
}

#[test]
fn the_model_is_asked_for_nothing_the_conversation_negotiated() {
    let model = Model::saying(vec!["a cat"]);
    let mut accounting = Accounting::new();
    let cancel = CancelToken::new();

    block_on(inspect(&model, asking(64), accounting.step(&cancel))).expect("a model that answered");

    assert_eq!(
        model.asked().options.provider,
        trogonai_harness_contracts::provider::ProviderOptions::default(),
        "the fixed image model neither caches prompts nor takes an effort level"
    );
}

#[test]
fn an_answer_is_bounded_while_it_arrives_rather_than_after() {
    let model = Model::saying(vec!["hello ", "world"]);
    let mut accounting = Accounting::new();
    let cancel = CancelToken::new();

    let inspection = block_on(inspect(&model, asking(8), accounting.step(&cancel))).expect("a model that answered");

    assert_eq!(inspection.answer.text(), "hello wo");
    assert_eq!(inspection.answer.total_bytes(), 11);
}

#[test]
fn an_answer_that_only_came_with_the_settled_turn_is_read_off_it() {
    let model = Model::answering(sends(Vec::new(), finished(Some("a tabby cat"))));
    let mut accounting = Accounting::new();
    let cancel = CancelToken::new();

    let inspection = block_on(inspect(&model, asking(7), accounting.step(&cancel))).expect("a model that answered");

    assert_eq!(inspection.answer.text(), "a tabby");
    assert_eq!(inspection.answer.total_bytes(), 11);
}

#[test]
fn a_turn_that_settled_with_nothing_to_read_is_not_an_empty_answer() {
    let model = Model::answering(sends(Vec::new(), finished(None)));
    let mut accounting = Accounting::new();
    let cancel = CancelToken::new();

    let failure = block_on(inspect(&model, asking(64), accounting.step(&cancel))).expect_err("a turn nobody answered");

    assert!(matches!(failure, InspectionFailureError::NoAnswer));
}

#[test]
fn a_model_that_refused_the_turn_is_reported_as_unavailable() {
    let model = Model::answering(Answer::Refuses(ProviderError::Malformed("no such model".into())));
    let mut accounting = Accounting::new();
    let cancel = CancelToken::new();

    let failure = block_on(inspect(&model, asking(64), accounting.step(&cancel))).expect_err("a model that refused");

    assert!(matches!(failure, InspectionFailureError::Unavailable(_)));
}

#[test]
fn a_caller_that_stopped_before_asking_is_told_so() {
    let model = Model::saying(vec!["a cat"]);
    let mut accounting = Accounting::new();
    let cancel = CancelToken::new();
    cancel.cancel();

    let failure = block_on(inspect(&model, asking(64), accounting.step(&cancel))).expect_err("a caller that stopped");

    assert!(matches!(failure, InspectionFailureError::Cancelled));
}

#[test]
fn a_stop_that_lands_as_the_turn_settles_is_still_a_stop() {
    let cancel = CancelToken::new();
    let mut model = Model::saying(vec!["a cat"]);
    model.cancels_when_done = Some(cancel.clone());
    let mut accounting = Accounting::new();

    let failure = block_on(inspect(&model, asking(64), accounting.step(&cancel)))
        .expect_err("a caller that stopped while the turn settled");

    assert!(
        matches!(failure, InspectionFailureError::Cancelled),
        "an answer nobody is waiting for is not handed back"
    );
}

#[test]
fn what_the_turn_spent_is_carried_back_with_the_answer() {
    let model = Model::answering(sends(
        vec!["a cat"],
        ProviderCompletion {
            usage: ProviderUsage {
                input_tokens: Some(1_200),
                output_tokens: Some(34),
                ..ProviderUsage::default()
            },
            ..finished(None)
        },
    ));
    let mut accounting = Accounting::new();
    let cancel = CancelToken::new();

    let inspection = block_on(inspect(&model, asking(64), accounting.step(&cancel))).expect("a model that answered");

    assert_eq!(
        inspection.usage,
        ToolUsage {
            input_tokens: 1_200,
            output_tokens: 34,
            web_search_requests: 0,
        }
    );
}
