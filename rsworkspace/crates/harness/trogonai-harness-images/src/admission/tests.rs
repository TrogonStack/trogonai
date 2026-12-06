use std::sync::{Arc, Mutex};

use trogonai_harness_host::Mode;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;
use crate::budget::CaptureBudget;
use crate::source::ImageReader;
use crate::store::SnapshotDirectory;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\ntrogonai-image-small";

struct Submission {
    reader: ImageReader,
    snapshots: SnapshotDirectory,
    said: Mutex<Vec<SemanticNotice>>,
}

impl Submission {
    fn over(files: MemoryFileSystem) -> Self {
        let parent = MemoryPrivateDir::new();
        let dir = parent.put_dir("snapshots", Mode::PRIVATE_DIR);
        Self {
            reader: ImageReader::new(Arc::new(files)),
            snapshots: SnapshotDirectory::new(dir, "/state/snapshots"),
            said: Mutex::new(Vec::new()),
        }
    }

    fn said(&self) -> Vec<SemanticNotice> {
        self.said.lock().expect("the notices are not poisoned").clone()
    }
}

#[async_trait]
impl ImageAdmission for Submission {
    async fn capture_image_attachment(
        &self,
        attachment: &mut ImageAttachment,
        source: ImageSource<'_>,
    ) -> Result<(), SnapshotFailureError> {
        match source {
            ImageSource::AtPath => {
                self.snapshots
                    .capture(&self.reader, attachment, &CaptureBudget::unbounded())
                    .await
            }
            ImageSource::Bytes(bytes) => {
                self.snapshots
                    .capture_bytes(attachment, bytes, &CaptureBudget::unbounded())
                    .await
            }
        }
    }

    async fn discard_image_snapshots(&self, attachments: &mut [ImageAttachment]) {
        self.snapshots.discard_snapshots(attachments).await;
    }

    async fn write_domain_notice(&self, notice: SemanticNotice) {
        self.said.lock().expect("the notices are not poisoned").push(notice);
    }
}

fn image(id: usize, path: &str) -> ImageAttachment {
    ImageAttachment {
        id,
        path: path.to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn oversized() -> Vec<u8> {
    let mut bytes = PNG.to_vec();
    bytes.resize(crate::badge::MAX_IMAGE_BYTES + 1, 0);
    bytes
}

#[test]
fn large_missing_and_corrupt_images_each_have_actionable_words() {
    assert_eq!(
        capture_rejection_notice(&SnapshotFailureError::TooLarge),
        Some(IMAGE_TOO_LARGE_NOTICE)
    );
    assert_eq!(
        capture_rejection_notice(&SnapshotFailureError::NotFound),
        Some(IMAGE_MISSING_NOTICE)
    );
    assert_eq!(
        capture_rejection_notice(&SnapshotFailureError::UnsupportedFormat),
        Some(IMAGE_CORRUPT_NOTICE)
    );
    assert_eq!(
        capture_rejection_notice(&SnapshotFailureError::Corrupt),
        Some(IMAGE_CORRUPT_NOTICE)
    );
    assert_eq!(
        capture_rejection_notice(&SnapshotFailureError::FormatMismatch),
        Some(IMAGE_CORRUPT_NOTICE)
    );
    assert_eq!(capture_rejection_notice(&SnapshotFailureError::InvalidImageId), None);
}

#[test]
fn a_captured_image_says_nothing_to_anybody() {
    let app = Submission::over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachment = image(1, "/work/a.png");

    let admitted = futures_executor::block_on(capture_image_attachment_for_admission(
        &app,
        &mut attachment,
        ImageSource::AtPath,
    ))
    .expect("a readable png is captured");

    assert_eq!(admitted, CaptureAdmission::Captured);
    assert!(attachment.snapshot_path.is_some());
    assert!(app.said().is_empty());
}

#[test]
fn an_image_over_the_limit_is_turned_away_with_a_notice() {
    let app = Submission::over(MemoryFileSystem::new().with_bytes("/work/big.png", oversized()));
    let mut attachment = image(1, "/work/big.png");

    let admitted = futures_executor::block_on(capture_image_attachment_for_admission(
        &app,
        &mut attachment,
        ImageSource::AtPath,
    ))
    .expect("an oversized image is a rejection and not an error");

    assert_eq!(admitted, CaptureAdmission::Rejected);
    assert!(attachment.snapshot_path.is_none());
    let said = app.said();
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].topic, "images");
    assert_eq!(said[0].tone, NoticeTone::Error);
    assert_eq!(said[0].body, IMAGE_TOO_LARGE_NOTICE);
}

#[test]
fn a_missing_image_is_turned_away_with_a_notice_rather_than_an_error() {
    let app = Submission::over(MemoryFileSystem::new());
    let mut attachment = image(1, "/work/missing.png");

    let admitted = futures_executor::block_on(capture_image_attachment_for_admission(
        &app,
        &mut attachment,
        ImageSource::AtPath,
    ))
    .expect("a missing image is a rejection with actionable guidance, not a bare error");

    assert_eq!(admitted, CaptureAdmission::Rejected);
    let said = app.said();
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].body, IMAGE_MISSING_NOTICE);
}

#[test]
fn a_failure_nobody_has_words_for_goes_back_to_the_caller() {
    let app = Submission::over(MemoryFileSystem::new());
    let mut attachment = image(0, "");

    let failure = futures_executor::block_on(capture_image_attachment_for_admission(
        &app,
        &mut attachment,
        ImageSource::Bytes(PNG),
    ))
    .expect_err("an image with no id has nowhere to be named and is not a rejection");

    assert_eq!(failure.label(), "InvalidImageId");
    assert!(app.said().is_empty());
}

#[test]
fn a_picture_with_no_file_behind_it_is_captured_from_the_bytes_it_carries() {
    let app = Submission::over(MemoryFileSystem::new());
    let mut attachment = image(1, "");

    let admitted = futures_executor::block_on(capture_image_attachment_for_admission(
        &app,
        &mut attachment,
        ImageSource::Bytes(PNG),
    ))
    .expect("bytes in hand need no file to be captured");

    assert_eq!(admitted, CaptureAdmission::Captured);
    assert!(attachment.snapshot_path.is_some());
}

#[test]
fn every_image_is_captured_when_every_image_can_be() {
    let app = Submission::over(
        MemoryFileSystem::new()
            .with_bytes("/work/a.png", PNG.to_vec())
            .with_bytes("/work/b.png", b"\xff\xd8\xffa small jpeg".to_vec()),
    );
    let mut attachments = vec![image(1, "/work/a.png"), image(2, "/work/b.png")];

    let admitted = futures_executor::block_on(capture_image_attachments_for_admission(&app, &mut attachments))
        .expect("two readable images are captured");

    assert_eq!(admitted, CaptureAdmission::Captured);
    assert!(attachments.iter().all(|one| one.snapshot_path.is_some()));
}

#[test]
fn one_oversized_image_is_withheld_while_the_rest_of_the_turn_goes_out() {
    let app = Submission::over(
        MemoryFileSystem::new()
            .with_bytes("/work/a.png", PNG.to_vec())
            .with_bytes("/work/big.png", oversized()),
    );
    let mut attachments = vec![image(1, "/work/a.png"), image(2, "/work/big.png")];

    let admitted = futures_executor::block_on(capture_image_attachments_for_admission(&app, &mut attachments))
        .expect("an oversized image is withheld rather than failing the batch");

    assert_eq!(admitted, CaptureAdmission::PartiallyWithheld);
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].id, 1);
    assert!(attachments[0].snapshot_path.is_some());
    let said = app.said();
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].body, IMAGE_TOO_LARGE_NOTICE);
}

#[test]
fn a_missing_image_is_withheld_while_a_readable_one_beside_it_still_goes_out() {
    let app = Submission::over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachments = vec![image(1, "/work/a.png"), image(2, "/work/missing.png")];

    let admitted = futures_executor::block_on(capture_image_attachments_for_admission(&app, &mut attachments))
        .expect("a missing image is withheld rather than failing the batch");

    assert_eq!(admitted, CaptureAdmission::PartiallyWithheld);
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].id, 1);
    assert!(attachments[0].snapshot_path.is_some());
    let said = app.said();
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].body, IMAGE_MISSING_NOTICE);
}

#[test]
fn every_image_withheld_still_reports_none_captured_rather_than_erroring() {
    let app = Submission::over(MemoryFileSystem::new().with_bytes("/work/big.png", oversized()));
    let mut attachments = vec![image(1, "/work/big.png")];

    let admitted = futures_executor::block_on(capture_image_attachments_for_admission(&app, &mut attachments))
        .expect("a batch of nothing but oversized images is still a withholding, not an error");

    assert_eq!(admitted, CaptureAdmission::PartiallyWithheld);
    assert!(attachments.is_empty());
}

#[test]
fn one_image_that_errors_still_takes_the_snapshots_before_it_with_it() {
    let app = Submission::over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachments = vec![image(1, "/work/a.png"), image(0, "/work/b.png")];

    let failure = futures_executor::block_on(capture_image_attachments_for_admission(&app, &mut attachments))
        .expect_err("an image with no id fails the batch rather than being withheld");

    assert_eq!(failure.label(), "InvalidImageId");
    assert!(attachments[0].snapshot_path.is_none());
    let left = futures_executor::block_on(app.snapshots.handle().children()).expect("the directory lists");
    assert!(left.is_empty());
}
