use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{ClipboardError, Mode};
use trogonai_harness_types::span::Span;

use super::*;
use crate::budget::CaptureBudget;
use crate::catalog::{ImageIdCounter, image_attachments_sorted_by_id};
use crate::expand::expand_placeholders_with_badges;
use crate::store::SnapshotDirectory;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\ntrogonai-image-marker";
const CLIPBOARD_PNG: &[u8] = b"\x89PNG\r\n\x1a\nclipboard";
const INPUT_BYTE_LIMIT: usize = 4096;

#[derive(Default)]
struct State {
    text: String,
    cursor: usize,
    tokens: Vec<ImagePlaceholderSpan>,
    pending: Vec<ImageAttachment>,
    transcript: String,
    notices: usize,
    last_tone: Option<NoticeTone>,
    vertical_resets: usize,
    history_boundaries: usize,
    footer_requested: bool,
}

struct Draft {
    state: Mutex<State>,
    counter: Mutex<ImageIdCounter>,
    reader: ImageReader,
    snapshots: Option<SnapshotDirectory>,
    capture_failure: Option<SnapshotFailureError>,
}

impl Draft {
    fn empty() -> Self {
        Self::over(MemoryFileSystem::new())
    }

    fn over(files: MemoryFileSystem) -> Self {
        Self {
            state: Mutex::new(State::default()),
            counter: Mutex::new(ImageIdCounter::default()),
            reader: ImageReader::new(Arc::new(files)),
            snapshots: None,
            capture_failure: None,
        }
    }

    fn with_snapshots(mut self) -> Self {
        let parent = MemoryPrivateDir::new();
        let dir = parent.put_dir("snapshots", Mode::PRIVATE_DIR);
        self.snapshots = Some(SnapshotDirectory::new(dir, "/state/snapshots"));
        self
    }

    fn failing_capture(mut self, failure: SnapshotFailureError) -> Self {
        self.capture_failure = Some(failure);
        self
    }

    fn starting_at(self, next: usize) -> Self {
        *self.counter.lock().expect("a test lock") = ImageIdCounter::starting_at(next);
        self
    }

    fn drafting(self, text: &str) -> Self {
        {
            let mut state = self.state.lock().expect("a test lock");
            state.text = text.to_owned();
            state.cursor = text.len();
        }
        self
    }

    fn at(self, cursor: usize) -> Self {
        self.state.lock().expect("a test lock").cursor = cursor;
        self
    }

    fn holding(self, pending: ImageAttachment) -> Self {
        self.state.lock().expect("a test lock").pending.push(pending);
        self
    }

    fn text(&self) -> String {
        self.state.lock().expect("a test lock").text.clone()
    }

    fn transcript(&self) -> String {
        self.state.lock().expect("a test lock").transcript.clone()
    }

    fn forget_transcript(&self) {
        self.state.lock().expect("a test lock").transcript.clear();
    }

    fn snapshot_files(&self) -> usize {
        let Some(snapshots) = &self.snapshots else {
            return 0;
        };
        block_on(snapshots.handle().children())
            .expect("the directory lists")
            .len()
    }

    fn badges(&self) -> String {
        let state = self.state.lock().expect("a test lock");
        let mut out = String::new();
        expand_placeholders_with_badges(&mut out, &state.text, &state.pending, None)
            .expect("a String never fails to be written to");
        out
    }
}

#[async_trait]
impl ImageAdmission for Draft {
    async fn capture_image_attachment(
        &self,
        attachment: &mut ImageAttachment,
        source: ImageSource<'_>,
    ) -> Result<(), SnapshotFailureError> {
        if let Some(failure) = &self.capture_failure {
            return Err(failure.clone());
        }
        let Some(snapshots) = &self.snapshots else {
            return Ok(());
        };
        match source {
            ImageSource::AtPath => {
                snapshots
                    .capture(&self.reader, attachment, &CaptureBudget::unbounded())
                    .await
            }
            ImageSource::Bytes(bytes) => {
                snapshots
                    .capture_bytes(attachment, bytes, &CaptureBudget::unbounded())
                    .await
            }
        }
    }

    async fn discard_image_snapshots(&self, attachments: &mut [ImageAttachment]) {
        if let Some(snapshots) = &self.snapshots {
            snapshots.discard_snapshots(attachments).await;
        }
    }

    async fn write_domain_notice(&self, notice: SemanticNotice) {
        let mut state = self.state.lock().expect("a test lock");
        state.notices += 1;
        state.last_tone = Some(notice.tone);
        state.transcript.push_str(&notice.body);
        state.transcript.push('\n');
    }
}

impl ImageComposer for Draft {
    fn input_byte_limit(&self) -> usize {
        INPUT_BYTE_LIMIT
    }

    fn can_insert(&self, added: usize, ceiling: usize) -> bool {
        let current = self.state.lock().expect("a test lock").text.len();
        current <= ceiling && added <= ceiling - current
    }

    fn cursor(&self) -> usize {
        self.state.lock().expect("a test lock").cursor
    }

    fn peek_next_image_id(&self) -> Option<usize> {
        self.counter.lock().expect("a test lock").peek()
    }

    fn take_next_image_id(&self) -> Option<usize> {
        self.counter.lock().expect("a test lock").allocate()
    }

    fn reset_vertical_navigation(&self) {
        self.state.lock().expect("a test lock").vertical_resets += 1;
    }

    fn insert_image_placeholder(&self, text: &str, span: ImagePlaceholderSpan) {
        let mut state = self.state.lock().expect("a test lock");
        let at = state.cursor;
        state.text.insert_str(at, text);
        for token in &mut state.tokens {
            let moved = Span::new(token.start, token.end)
                .expect("a token span is never backwards")
                .after_insert(at, text.len())
                .expect("an insertion beside a token moves it");
            token.start = moved.start();
            token.end = moved.end();
        }
        state.tokens.push(span);
        state.cursor = at + text.len();
    }

    fn history_boundary(&self) {
        self.state.lock().expect("a test lock").history_boundaries += 1;
    }

    fn pending_images(&self) -> Vec<ImageAttachment> {
        self.state.lock().expect("a test lock").pending.clone()
    }

    fn push_pending_image(&self, attachment: ImageAttachment) {
        self.state.lock().expect("a test lock").pending.push(attachment);
    }

    fn clear_pending_images(&self) {
        let mut state = self.state.lock().expect("a test lock");
        state.tokens.clear();
        state.pending.clear();
    }

    fn request_footer_render(&self) {
        self.state.lock().expect("a test lock").footer_requested = true;
    }
}

struct Pasteboard(Result<Option<Vec<u8>>, ClipboardError>);

#[async_trait]
impl Clipboard for Pasteboard {
    async fn copy(&self, _text: &str) -> Result<(), ClipboardError> {
        Ok(())
    }

    async fn image(&self) -> Result<Option<Vec<u8>>, ClipboardError> {
        self.0.clone()
    }
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/work").expect("an absolute root")
}

fn images() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_bytes("/work/shot.png", PNG.to_vec())
        .with_bytes("/work/one.png", PNG.to_vec())
        .with_bytes("/work/two.png", PNG.to_vec())
        .with_bytes("/work/three.png", PNG.to_vec())
        .with_bytes("/work/note.txt", b"plain text".to_vec())
}

fn attach(app: &Draft, path: &str) -> Result<(), ImageNotInsertedError> {
    block_on(attach_path(app, &app.reader, &root(), path))
}

fn attachment(id: usize, path: &str) -> ImageAttachment {
    ImageAttachment {
        id,
        path: path.to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

#[test]
fn a_path_that_is_nothing_but_spaces_gets_the_usage_line() {
    let app = Draft::empty();

    attach(&app, " \t ").expect("a usage line is not a failure");

    assert!(app.transcript().contains("usage: /image <path>"));
    assert_eq!(
        app.state.lock().expect("a test lock").last_tone,
        Some(NoticeTone::Error)
    );
    assert!(app.pending_images().is_empty());
}

#[test]
fn an_attached_image_leaves_a_placeholder_at_the_caret_and_an_attachment_behind_it() {
    let app = Draft::over(images());

    attach(&app, "/work/shot.png").expect("a readable png attaches");

    let pending = app.pending_images();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].media_type, "image/png");
    assert_eq!(pending[0].id, 1);
    assert_eq!(app.text(), "[Image #1]");
    let state = app.state.lock().expect("a test lock");
    assert_eq!(state.cursor, "[Image #1]".len());
    assert_eq!(state.tokens.len(), 1);
    assert_eq!(state.tokens[0].start, 0);
    assert_eq!(state.tokens[0].end, "[Image #1]".len());
    assert!(state.transcript.contains("attached image: shot.png"));
}

#[test]
fn a_relative_path_is_read_from_the_workspace() {
    let app = Draft::over(images());

    attach(&app, "shot.png").expect("a path inside the workspace attaches");

    assert_eq!(app.pending_images()[0].path, "/work/shot.png");
}

#[test]
fn an_id_is_never_handed_out_twice_in_a_session() {
    let app = Draft::over(images());

    attach(&app, "/work/one.png").expect("the first image attaches");
    attach(&app, "/work/two.png").expect("the second image attaches");
    assert_eq!(app.text(), "[Image #1][Image #2]");
    assert_eq!(app.badges(), "[Image 1][Image 2]");

    app.clear_pending_images();
    {
        let mut state = app.state.lock().expect("a test lock");
        state.text.clear();
        state.cursor = 0;
    }

    attach(&app, "/work/three.png").expect("the third image attaches");
    let pending = app.pending_images();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, 3);
    assert_eq!(app.text(), "[Image #3]");
    assert_eq!(app.badges(), "[Image 3]");
}

#[test]
fn a_resumed_session_carries_on_from_the_ids_it_restored() {
    let restored = [attachment(1, "/tmp/one.png"), attachment(2, "/tmp/two.png")];
    let bounds = crate::catalog::calculate_next_image_id(&restored).expect("a catalog with ids has bounds");
    let app = Draft::over(images()).starting_at(bounds.next_id);

    attach(&app, "/work/shot.png").expect("a readable png attaches");

    assert_eq!(app.pending_images()[0].id, 3);
    assert_eq!(app.badges(), "[Image 3]");
}

#[test]
fn an_image_the_provider_will_not_take_leaves_the_draft_exactly_as_it_was() {
    let mut huge = PNG.to_vec();
    huge.resize(crate::badge::MAX_IMAGE_BYTES + 1, 0);
    let app = Draft::over(images().with_bytes("/work/huge.png", huge))
        .with_snapshots()
        .starting_at(8)
        .holding(attachment(7, "/tmp/existing.png"))
        .drafting("draft [Image #7]");

    attach(&app, "/work/huge.png").expect("an oversized image is a notice and not a failure");

    assert_eq!(app.text(), "draft [Image #7]");
    let pending = app.pending_images();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, 7);
    assert_eq!(pending[0].path, "/tmp/existing.png");
    assert_eq!(app.state.lock().expect("a test lock").notices, 1);
    assert_eq!(
        app.state.lock().expect("a test lock").last_tone,
        Some(NoticeTone::Error)
    );
    assert_eq!(app.transcript(), "image exceeds the 20 MiB limit\n");
    assert_eq!(app.snapshot_files(), 0);

    app.forget_transcript();
    attach(&app, "/work/shot.png").expect("the next image still attaches");

    let pending = app.pending_images();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[1].id, 8);
    assert!(app.text().contains("[Image #8]"));
    assert_eq!(app.snapshot_files(), 1);
}

#[test]
fn a_capture_failure_nobody_has_words_for_says_nothing_and_changes_nothing() {
    for failure in [
        SnapshotFailureError::Abandoned(crate::budget::CaptureAbandonedError::Cancelled),
        SnapshotFailureError::Abandoned(crate::budget::CaptureAbandonedError::TimedOut),
        SnapshotFailureError::NotRegularFile,
    ] {
        let app = Draft::over(images()).failing_capture(failure.clone()).drafting("draft");

        let stopped = attach(&app, "/work/shot.png").expect_err("a capture nobody has words for fails the command");

        assert_eq!(stopped, ImageNotInsertedError::Capture(failure));
        assert_eq!(app.text(), "draft");
        assert!(app.pending_images().is_empty());
        assert_eq!(app.state.lock().expect("a test lock").notices, 0);
    }
}

#[test]
fn a_successful_attach_forgets_the_column_a_vertical_move_was_aiming_for() {
    let app = Draft::over(images());

    attach(&app, "/work/shot.png").expect("a readable png attaches");

    assert_eq!(app.state.lock().expect("a test lock").vertical_resets, 1);
}

#[test]
fn a_placeholder_that_exactly_fills_the_limit_still_goes_in() {
    let filled = "x".repeat(INPUT_BYTE_LIMIT - "[Image #1]".len());
    let app = Draft::over(images()).drafting(&filled);

    attach(&app, "/work/shot.png").expect("a placeholder that fits attaches");

    assert_eq!(app.text().len(), INPUT_BYTE_LIMIT);
    let pending = app.pending_images();
    assert_eq!(pending.len(), 1);
    assert!(image_attachments_sorted_by_id(&pending));
}

#[test]
fn a_placeholder_one_byte_too_long_changes_nothing_and_spends_no_id() {
    let filled = "x".repeat(INPUT_BYTE_LIMIT - "[Image #1]".len() + 1);
    let app = Draft::over(images()).drafting(&filled);

    attach(&app, "/work/shot.png").expect("a full draft is a notice and not a failure");

    assert_eq!(app.text(), filled);
    assert!(app.pending_images().is_empty());
    assert_eq!(app.peek_next_image_id(), Some(1));
    assert!(app.transcript().contains("input is full"));
}

#[test]
fn an_image_with_no_id_left_to_give_changes_nothing() {
    let app = Draft::empty().starting_at(usize::MAX);

    let stopped = block_on(insert_image_at_cursor(
        &app,
        attachment(0, "/tmp/overflow.png"),
        ImageSource::AtPath,
    ))
    .expect_err("an id that cannot be followed is refused");

    assert_eq!(stopped, ImageNotInsertedError::NoIdsLeft);
    assert_eq!(app.text(), "");
    assert!(app.pending_images().is_empty());
    assert_eq!(app.peek_next_image_id(), Some(usize::MAX));
}

#[test]
fn a_pasted_picture_ends_up_pointing_at_the_snapshot_that_holds_it() {
    let app = Draft::empty().with_snapshots();
    let clipboard = Pasteboard(Ok(Some(CLIPBOARD_PNG.to_vec())));

    block_on(attach_clipboard(&app, &clipboard)).expect("a picture on the clipboard attaches");

    let pending = app.pending_images();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].path, pending[0].snapshot_path.clone().unwrap());
    assert_eq!(pending[0].media_type, "image/png");
    assert_eq!(app.text(), "[Image #1]");
    assert!(app.state.lock().expect("a test lock").footer_requested);

    let verified = block_on(
        app.snapshots
            .as_ref()
            .expect("this draft keeps snapshots")
            .load_verified(&pending[0], &CaptureBudget::unbounded()),
    )
    .expect("the snapshot reads back as what was captured");
    assert_eq!(verified.bytes(), CLIPBOARD_PNG);
}

#[test]
fn a_pasted_picture_with_nowhere_to_go_leaves_nothing_pending() {
    let filled = "x".repeat(INPUT_BYTE_LIMIT);
    let app = Draft::empty().with_snapshots().drafting(&filled);
    let clipboard = Pasteboard(Ok(Some(CLIPBOARD_PNG.to_vec())));

    block_on(attach_clipboard(&app, &clipboard)).expect("a full draft is not a failure");

    assert_eq!(app.text(), filled);
    assert!(app.pending_images().is_empty());
    assert_eq!(app.snapshot_files(), 0);
    assert!(app.transcript().contains("input is full"));
    assert!(!app.state.lock().expect("a test lock").footer_requested);
}

#[test]
fn a_pasted_picture_the_capture_turned_away_leaves_nothing_pending() {
    let app = Draft::empty()
        .with_snapshots()
        .failing_capture(SnapshotFailureError::TooLarge);
    let clipboard = Pasteboard(Ok(Some(CLIPBOARD_PNG.to_vec())));

    block_on(attach_clipboard(&app, &clipboard)).expect("a rejection is not a failure");

    assert!(app.pending_images().is_empty());
    assert_eq!(app.text(), "");
    assert!(app.transcript().contains("image exceeds the 20 MiB limit"));
}

#[test]
fn a_pasted_picture_the_capture_could_not_finish_leaves_nothing_pending() {
    let app = Draft::empty()
        .with_snapshots()
        .failing_capture(SnapshotFailureError::NotRegularFile);
    let clipboard = Pasteboard(Ok(Some(CLIPBOARD_PNG.to_vec())));

    let stopped =
        block_on(attach_clipboard(&app, &clipboard)).expect_err("a capture nobody has words for fails the command");

    assert_eq!(
        stopped,
        ImageNotInsertedError::Capture(SnapshotFailureError::NotRegularFile)
    );
    assert!(app.pending_images().is_empty());
    assert_eq!(app.text(), "");
}

#[test]
fn a_clipboard_with_no_picture_on_it_says_so() {
    let app = Draft::empty();

    block_on(attach_clipboard(&app, &Pasteboard(Ok(None)))).expect("an empty clipboard is not a failure");

    assert!(app.transcript().contains("no image found on clipboard"));
    assert!(!app.state.lock().expect("a test lock").footer_requested);
}

#[test]
fn a_host_with_no_pasteboard_says_nothing_at_all() {
    let app = Draft::empty();

    block_on(attach_clipboard(&app, &Pasteboard(Err(ClipboardError::Unsupported))))
        .expect("a host without a pasteboard is not a failure");

    assert!(app.transcript().is_empty());
    assert!(!app.state.lock().expect("a test lock").footer_requested);
}

#[test]
fn a_placeholder_goes_in_where_the_caret_is_and_ends_the_undo_step() {
    let app = Draft::over(images()).drafting("abXY").at(2);

    attach(&app, "/work/shot.png").expect("a readable png attaches");

    assert_eq!(app.text(), "ab[Image #1]XY");
    let state = app.state.lock().expect("a test lock");
    assert_eq!(state.cursor, "ab[Image #1]".len());
    assert_eq!(state.history_boundaries, 1);
}

#[test]
fn ids_follow_the_order_images_were_attached_and_not_where_they_landed() {
    let app = Draft::over(images()).drafting("hello");

    attach(&app, "/work/one.png").expect("the first image attaches");
    let app = app.at(0);
    attach(&app, "/work/two.png").expect("the second image attaches");

    assert_eq!(app.text(), "[Image #2]hello[Image #1]");
    let pending = app.pending_images();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].id, 1);
    assert_eq!(pending[1].id, 2);
    assert!(image_attachments_sorted_by_id(&pending));
}

#[test]
fn a_path_naming_nothing_and_a_path_naming_something_that_is_not_an_image_each_say_so() {
    let missing = Draft::over(images());
    attach(&missing, "/work/definitely-missing.png").expect("a missing file is a notice");
    assert!(missing.transcript().contains("image file not found"));
    assert_eq!(
        missing.state.lock().expect("a test lock").last_tone,
        Some(NoticeTone::Error)
    );
    assert!(missing.pending_images().is_empty());

    let unsupported = Draft::over(images());
    attach(&unsupported, "/work/note.txt").expect("a file that is not an image is a notice");
    assert!(unsupported.transcript().contains("unsupported image type"));
    assert!(unsupported.pending_images().is_empty());
}

#[test]
fn the_pending_list_reads_back_as_names_and_formats_and_can_be_let_go_of() {
    let app = Draft::empty();

    block_on(manage_pending(&app, ""));
    assert!(app.transcript().contains("no pending images"));
    app.forget_transcript();

    app.push_pending_image(attachment(1, "/tmp/a.png"));
    app.push_pending_image(ImageAttachment {
        media_type: "image/jpeg".to_owned(),
        ..attachment(2, "/tmp/b.jpeg")
    });

    block_on(manage_pending(&app, "list"));
    assert_eq!(
        app.transcript(),
        "2 pending\n - a.png (image/png)\n - b.jpeg (image/jpeg)\n"
    );

    app.forget_transcript();
    block_on(manage_pending(&app, "clear"));
    assert!(app.transcript().contains("cleared pending images"));
    assert!(app.pending_images().is_empty());
}

#[test]
fn a_name_is_the_last_thing_on_a_path_however_the_path_is_spelled() {
    assert_eq!(basename("/tmp/a.png"), "a.png");
    assert_eq!(basename("a.png"), "a.png");
    assert_eq!(basename("/tmp/dir/"), "dir");
    assert_eq!(basename(""), "");
}

#[test]
fn a_clipboard_that_broke_is_said_out_loud_rather_than_passed_on() {
    let app = Draft::empty();

    block_on(attach_clipboard(
        &app,
        &Pasteboard(Ok(Some(b"just some text".to_vec()))),
    ))
    .expect("bytes that are not a picture are a notice");

    assert!(
        app.transcript()
            .contains("failed to paste clipboard image: UnsupportedImageType")
    );
    assert!(app.pending_images().is_empty());
}

#[test]
fn a_path_that_needs_no_reading_is_still_trimmed_before_it_is_read() {
    let app = Draft::over(images());

    attach(&app, "  /work/shot.png\t").expect("a padded path is the path");

    assert_eq!(app.pending_images()[0].path, "/work/shot.png");
}

#[test]
fn nothing_is_written_to_a_draft_by_a_command_that_only_reads_it() {
    let app = Draft::over(images()).drafting("untouched");

    block_on(manage_pending(&app, ""));

    assert_eq!(app.text(), "untouched");
    assert!(app.pending_images().is_empty());
}
