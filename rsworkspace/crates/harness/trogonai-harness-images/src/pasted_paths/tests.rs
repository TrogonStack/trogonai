use std::sync::Mutex;

use async_trait::async_trait;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::badge::MAX_IMAGE_BYTES;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\ntrogonai-image-marker of the file";

#[derive(Default)]
struct Admission {
    notices: Mutex<Vec<String>>,
    discarded: Mutex<usize>,
}

#[async_trait]
impl ImageAdmission for Admission {
    async fn capture_image_attachment(
        &self,
        _attachment: &mut ImageAttachment,
        _source: ImageSource<'_>,
    ) -> Result<(), SnapshotFailureError> {
        Ok(())
    }

    async fn discard_image_snapshots(&self, attachments: &mut [ImageAttachment]) {
        *self.discarded.lock().expect("a test lock") += attachments.len();
    }

    async fn write_domain_notice(&self, notice: SemanticNotice) {
        self.notices.lock().expect("a test lock").push(notice.body);
    }
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/work").expect("an absolute root")
}

fn files() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_bytes("/work/shot.png", PNG.to_vec())
        .with_bytes("/work/two.PNG", PNG.to_vec())
        .with_bytes("/work/my shot.png", PNG.to_vec())
        .with_bytes("/work/sub/deep.png", PNG.to_vec())
        .with_bytes("/work/note.txt", b"plain text".to_vec())
}

fn promote(
    files: MemoryFileSystem,
    first_id: usize,
    text: &str,
) -> (Result<PromotedPaste, PastePromotionError>, Admission) {
    let admission = Admission::default();
    let reader = ImageReader::new(std::sync::Arc::new(files));
    let result = futures_executor::block_on(promote_pasted_image_paths(&admission, &reader, &root(), first_id, text));
    (result, admission)
}

#[test]
fn trailing_sentence_punctuation_stays_outside_the_placeholder() {
    let (result, _) = promote(files(), 1, "see /work/shot.png, then /work/two.PNG.");

    let pasted = result.expect("the paste promotes");
    assert_eq!(pasted.text, "see [Image #1], then [Image #2].");
    assert_eq!(pasted.images.len(), 2);
}

#[test]
fn a_path_naming_no_file_stays_text() {
    let (result, admission) = promote(files(), 1, "/work/missing.png");

    let pasted = result.expect("a missing file is not a failure");
    assert!(pasted.attached_nothing());
    assert_eq!(pasted.text, "/work/missing.png");
    assert!(admission.notices.lock().expect("a test lock").is_empty());
}

#[test]
fn a_path_with_a_non_image_extension_stays_text() {
    let (result, _) = promote(files(), 1, "/work/note.txt");

    let pasted = result.expect("text is left alone");
    assert!(pasted.attached_nothing());
    assert_eq!(pasted.text, "/work/note.txt");
}

#[test]
fn a_quoted_path_with_spaces_becomes_one_placeholder() {
    let (result, _) = promote(files(), 4, "\"/work/my shot.png\"");

    let pasted = result.expect("the paste promotes");
    assert_eq!(pasted.text, "[Image #4]");
    assert_eq!(pasted.images[0].id, 4);
}

#[test]
fn a_relative_path_is_read_from_the_workspace_root() {
    let (result, _) = promote(files(), 1, "sub/deep.png");

    let pasted = result.expect("the paste promotes");
    assert_eq!(pasted.text, "[Image #1]");
    assert_eq!(pasted.images.len(), 1);
}

#[test]
fn an_image_over_the_limit_stays_text_and_the_person_is_told() {
    let mut big = PNG.to_vec();
    big.resize(MAX_IMAGE_BYTES + 1, 0);
    let files = files().with_bytes("/work/big.png", big);

    let (result, admission) = promote(files, 1, "/work/big.png /work/shot.png");

    let pasted = result.expect("a refused image is not a failure");
    assert_eq!(pasted.text, "/work/big.png [Image #1]");
    assert_eq!(
        *admission.notices.lock().expect("a test lock"),
        vec![IMAGE_TOO_LARGE_NOTICE.to_owned()]
    );
}

#[test]
fn running_out_of_ids_attaches_nothing_and_discards_what_was_captured() {
    let (result, admission) = promote(files(), usize::MAX, "/work/shot.png /work/two.PNG");

    assert_eq!(result, Err(PastePromotionError::NoIdsLeft));
    assert_eq!(*admission.discarded.lock().expect("a test lock"), 1);
}
