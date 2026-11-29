use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::Stream;
use futures_executor::block_on;
use sha2::{Digest as _, Sha256};
use trogonai_harness_config::{Limit, LimitSource, Resolved};
use trogonai_harness_contracts::{EventStream, ProviderError, ProviderRequest, StreamEvent};
use trogonai_harness_gateway::CallOrigin;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_images::{SnapshotLoader, SnapshotUnreadableError, VerifiedSnapshot};
use trogonai_harness_tooling::command_admission::VisionPathExecutionAuthority;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{FileIdentity, FileKind};
use trogonai_harness_types::{FinishReason, ModelId, ProviderUsage};

use super::*;
use crate::tool_contracts::ToolExecutionStatus;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbody";
const APPROVED: &str = "/private/receipts/scan.png";

struct Model {
    asked: Mutex<Vec<ProviderRequest>>,
    answer: String,
}

impl Model {
    fn saying(answer: String) -> Self {
        Self {
            asked: Mutex::new(Vec::new()),
            answer,
        }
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
        let events = vec![
            Ok(StreamEvent::Content(self.answer.clone())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                finish_reason: Some(FinishReason::Stop),
                usage: ProviderUsage::default(),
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

struct Loader;

impl SnapshotLoader for Loader {
    fn load(&self, attachment: &ImageAttachment) -> Result<VerifiedSnapshot, SnapshotUnreadableError> {
        Ok(VerifiedSnapshot::verify(attachment, PNG.to_vec()).expect("bytes that match their record"))
    }
}

struct Capture {
    refusal: Option<BoundCaptureError>,
    read: Mutex<Vec<usize>>,
    discarded: Mutex<Vec<usize>>,
}

impl Capture {
    fn reading_everything() -> Self {
        Self {
            refusal: None,
            read: Mutex::new(Vec::new()),
            discarded: Mutex::new(Vec::new()),
        }
    }

    fn refusing(refusal: BoundCaptureError) -> Self {
        Self {
            refusal: Some(refusal),
            ..Self::reading_everything()
        }
    }

    fn read(&self) -> Vec<usize> {
        self.read.lock().expect("reads are recorded").clone()
    }

    fn discarded(&self) -> Vec<usize> {
        self.discarded.lock().expect("discards are recorded").clone()
    }
}

impl BoundImageCapture for Capture {
    fn capture(
        &self,
        target: &VisionPathExecutionTarget,
        image_id: usize,
    ) -> Result<ImageAttachment, BoundCaptureError> {
        if let Some(refusal) = self.refusal {
            return Err(refusal);
        }
        self.read.lock().expect("reads are recorded").push(image_id);
        Ok(ImageAttachment {
            id: image_id,
            path: target.canonical_path.clone(),
            media_type: "image/png".to_owned(),
            snapshot_path: Some(format!("/tmp/snapshots/image-{image_id}.bin")),
            snapshot_sha256: Some(digest()),
        })
    }

    fn discard(&self, images: &[ImageAttachment]) {
        self.discarded
            .lock()
            .expect("discards are recorded")
            .extend(images.iter().map(|image| image.id));
    }
}

fn digest() -> String {
    Sha256::digest(PNG).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn catalog(ids: &[usize]) -> Vec<ImageAttachment> {
    ids.iter()
        .map(|&id| ImageAttachment {
            id,
            path: format!("/home/someone/page-{id}.png"),
            media_type: "image/png".to_owned(),
            snapshot_path: Some(format!("/tmp/snapshots/image-{id}.bin")),
            snapshot_sha256: Some(digest()),
        })
        .collect()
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

fn by_ids(ids: &[usize]) -> VisionRequest {
    VisionRequest {
        source: VisionSource::ImageIds(ids.to_vec()),
        focus: "read every legible word".to_owned(),
    }
}

fn by_paths(paths: &[&str]) -> VisionRequest {
    VisionRequest {
        source: VisionSource::Paths(paths.iter().map(|&path| path.to_owned()).collect()),
        focus: "read every legible word".to_owned(),
    }
}

fn approving(paths: &[&str]) -> ToolExecutionAuthority<'static> {
    ToolExecutionAuthority::VisionPaths(VisionPathExecutionAuthority {
        targets: paths
            .iter()
            .map(|&path| VisionPathExecutionTarget {
                canonical_path: path.to_owned(),
                identity: FileIdentity {
                    birth: trogonai_harness_types::FileBirth::Unreported,
                    device: 1,
                    inode: 2,
                    kind: FileKind::File,
                },
            })
            .collect(),
    })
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

fn run(
    model: &Model,
    request: &VisionRequest,
    authority: &ToolExecutionAuthority<'_>,
    authorized: &[ImageAttachment],
    capture: &Capture,
) -> Result<ToolExecutionResult, VisionCallError> {
    let tracer = Tracer::disabled();
    let loader = Loader;
    let runtime = VisionRuntime {
        loader: &loader,
        tracer: &tracer,
        trace_context: TraceContext::new(),
        output_limit: Resolved {
            limit: Limit::Bytes(4096),
            source: LimitSource::CompiledDefault,
        },
    };
    let images = VisionImages { authorized, capture };
    let mut turn = Turn::new();
    block_on(run_vision_call(
        request,
        authority,
        model,
        &images,
        &runtime,
        &mut turn.accounting(),
    ))
}

#[test]
fn a_call_naming_ids_reads_the_images_the_turn_had_already_authorized() {
    let model = Model::saying(evidence_for(&[1, 2]));
    let capture = Capture::reading_everything();

    let result = run(
        &model,
        &by_ids(&[1, 2]),
        &ToolExecutionAuthority::Ordinary,
        &catalog(&[1, 2]),
        &capture,
    )
    .expect("a call nobody stopped");

    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert!(result.model_output.contains("\"image_id\":1"));
    assert!(capture.read().is_empty());
}

#[test]
fn a_call_naming_ids_on_an_authority_granted_for_paths_is_refused() {
    let model = Model::saying(evidence_for(&[1]));
    let capture = Capture::reading_everything();

    let error = run(&model, &by_ids(&[1]), &approving(&[APPROVED]), &catalog(&[1]), &capture)
        .expect_err("an authority that was never granted for ids");

    assert!(matches!(error, VisionCallError::Unauthorized));
    assert_eq!(model.calls(), 0);
}

#[test]
fn a_call_naming_paths_on_the_ordinary_authority_is_refused() {
    let model = Model::saying(evidence_for(&[1]));
    let capture = Capture::reading_everything();

    let error = run(
        &model,
        &by_paths(&[APPROVED]),
        &ToolExecutionAuthority::Ordinary,
        &[],
        &capture,
    )
    .expect_err("an authority that never approved a path");

    assert!(matches!(error, VisionCallError::Unauthorized));
    assert!(capture.read().is_empty());
}

#[test]
fn a_call_naming_more_paths_than_were_approved_is_refused() {
    let model = Model::saying(evidence_for(&[1, 2]));
    let capture = Capture::reading_everything();

    let error = run(
        &model,
        &by_paths(&[APPROVED, "/private/receipts/other.png"]),
        &approving(&[APPROVED]),
        &[],
        &capture,
    )
    .expect_err("more paths than were approved");

    assert!(matches!(error, VisionCallError::Unauthorized));
    assert!(capture.read().is_empty());
}

#[test]
fn an_approved_path_reaches_the_image_model_as_a_catalog_id_and_never_as_a_path() {
    let model = Model::saying(evidence_for(&[1]));
    let capture = Capture::reading_everything();

    let result =
        run(&model, &by_paths(&[APPROVED]), &approving(&[APPROVED]), &[], &capture).expect("a call nobody stopped");

    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(capture.read(), vec![1]);
    assert_eq!(model.calls(), 1);
    assert!(!format!("{:?}", model.asked(0)).contains(APPROVED));
    assert!(!result.model_output.contains(APPROVED));
}

#[test]
fn everything_read_for_a_call_is_thrown_away_once_it_ends() {
    let model = Model::saying(evidence_for(&[1, 2]));
    let capture = Capture::reading_everything();

    run(
        &model,
        &by_paths(&[APPROVED, "/private/receipts/other.png"]),
        &approving(&[APPROVED, "/private/receipts/other.png"]),
        &[],
        &capture,
    )
    .expect("a call nobody stopped");

    assert_eq!(capture.discarded(), vec![1, 2]);
}

#[test]
fn an_image_that_is_no_longer_the_one_that_was_approved_fails_the_call() {
    let model = Model::saying(evidence_for(&[1]));
    let capture = Capture::refusing(BoundCaptureError::TargetChanged);

    let result = run(&model, &by_paths(&[APPROVED]), &approving(&[APPROVED]), &[], &capture)
        .expect("a swapped file is a failure rather than an abort");

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert_eq!(result.status_detail.as_deref(), Some("ImageTargetChanged"));
    assert!(!result.model_output.contains(APPROVED));
    assert_eq!(model.calls(), 0);
}

#[test]
fn a_call_stopped_while_reading_an_approved_path_has_nothing_to_report() {
    let model = Model::saying(evidence_for(&[1]));
    let capture = Capture::refusing(BoundCaptureError::Cancelled);

    let error = run(&model, &by_paths(&[APPROVED]), &approving(&[APPROVED]), &[], &capture)
        .expect_err("a call the person stopped");

    assert!(matches!(error, VisionCallError::Aborted(VisionAbortedError::Cancelled)));
}

#[test]
fn a_path_that_could_not_be_read_says_what_went_wrong_rather_than_where() {
    let model = Model::saying(evidence_for(&[1]));
    let capture = Capture::refusing(BoundCaptureError::TooLarge);

    let result = run(&model, &by_paths(&[APPROVED]), &approving(&[APPROVED]), &[], &capture)
        .expect("an unreadable image is a failure rather than an abort");

    assert_eq!(result.status_detail.as_deref(), Some("ImageTooLarge"));
    assert!(result.model_output.contains("ImageTooLarge"));
    assert!(result.model_output.contains("20 MiB"));
    assert!(!result.model_output.contains(APPROVED));
}
