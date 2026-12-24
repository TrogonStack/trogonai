use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\ntrogonai-image-marker of the file";

fn reader(files: MemoryFileSystem) -> ImageReader {
    ImageReader::new(Arc::new(files))
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/work").expect("an absolute workspace root")
}

#[test]
fn a_file_larger_than_its_header_is_still_read_by_its_header() {
    let reader = reader(MemoryFileSystem::new().with_bytes("/work/shot.png", PNG.to_vec()));

    let attachment =
        futures_executor::block_on(reader.load("/work/shot.png")).expect("a png is a png however long it is");

    assert_eq!(attachment.media_type, "image/png");
    assert_eq!(attachment.path, "/work/shot.png");
}

#[test]
fn a_file_shorter_than_the_header_window_reads_only_what_is_there() {
    let reader = reader(MemoryFileSystem::new().with_bytes("/work/tiny.png", b"\x89PNG\r\n\x1a\n".to_vec()));

    let attachment = futures_executor::block_on(reader.load("/work/tiny.png")).expect("eight bytes is a png");

    assert_eq!(attachment.media_type, "image/png");
}

#[test]
fn a_file_that_is_not_an_image_at_all_is_refused_by_its_first_bytes() {
    let reader = reader(MemoryFileSystem::new().with_file("/work/note.txt", "plain text"));

    let failure = futures_executor::block_on(reader.load("/work/note.txt")).expect_err("text is not an image");

    assert_eq!(failure, ImageUnreadableError::UnsupportedFormat);
    assert_eq!(failure.label(), "UnsupportedImageType");
}

#[test]
fn a_path_naming_nothing_reports_that_and_nothing_else() {
    let reader = reader(MemoryFileSystem::new());

    let failure = futures_executor::block_on(reader.load("/work/missing.png")).expect_err("nothing is there");

    assert_eq!(failure, ImageUnreadableError::NotFound);
    assert!(failure.is_only_a_mention());
}

#[test]
fn a_directory_is_not_an_image_however_it_is_spelled() {
    let reader = reader(MemoryFileSystem::new().with_directory("/work/pictures"));

    let failure =
        futures_executor::block_on(reader.load("/work/pictures")).expect_err("a directory holds images, it is not one");

    assert_eq!(failure, ImageUnreadableError::NotRegularFile);
}

#[test]
fn a_relative_mention_resolves_against_the_workspace() {
    let reader = reader(MemoryFileSystem::new().with_bytes("/work/shot.png", PNG.to_vec()));

    let attachment =
        futures_executor::block_on(reader.load_user(&root(), "shot.png")).expect("a workspace relative path resolves");

    assert_eq!(attachment.path, "/work/shot.png");
}

#[test]
fn finder_style_escaped_spaces_are_unescaped_before_the_path_is_resolved() {
    let reader = reader(MemoryFileSystem::new().with_bytes("/work/my shot.png", PNG.to_vec()));

    let attachment =
        futures_executor::block_on(reader.load("/work/my\\ shot.png")).expect("an escaped space is a space");

    assert_eq!(attachment.path, "/work/my shot.png");
}

#[test]
fn a_mention_of_a_real_image_becomes_a_placeholder_and_an_attachment() {
    let reader = reader(MemoryFileSystem::new().with_bytes("/work/shot.png", PNG.to_vec()));

    let extracted =
        futures_executor::block_on(reader.extract_inline_image_attachments(&root(), "look at shot.png please", 1))
            .expect("a readable mention is promoted");

    assert_eq!(extracted.text, "look at [Image #1] please");
    assert_eq!(extracted.images.len(), 1);
    assert_eq!(extracted.images[0].id, 1);
    assert_eq!(extracted.images[0].path, "/work/shot.png");
    assert_eq!(
        extracted.image_spans,
        vec![ImagePlaceholderSpan {
            start: "look at ".len(),
            end: "look at [Image #1]".len(),
            id: 1,
        }]
    );
}

#[test]
fn a_mention_of_a_file_that_is_not_there_stays_the_words_that_were_written() {
    let reader = reader(MemoryFileSystem::new());

    let extracted =
        futures_executor::block_on(reader.extract_inline_image_attachments(&root(), "see missing.png about it", 1))
            .expect("a mention nobody can read is not a failure");

    assert_eq!(extracted.text, "see missing.png about it");
    assert!(extracted.images.is_empty());
    assert!(extracted.image_spans.is_empty());
}

#[test]
fn a_mention_of_something_that_is_not_an_image_stays_the_words_that_were_written() {
    let reader = reader(MemoryFileSystem::new().with_file("/work/note.png", "plain text"));

    let extracted = futures_executor::block_on(reader.extract_inline_image_attachments(&root(), "note.png", 1))
        .expect("an unsupported format is not a failure");

    assert_eq!(extracted.text, "note.png");
    assert!(extracted.images.is_empty());
}

#[test]
fn several_mentions_take_ids_in_the_order_they_appear() {
    let reader = reader(
        MemoryFileSystem::new()
            .with_bytes("/work/a.png", PNG.to_vec())
            .with_bytes("/work/b.png", PNG.to_vec()),
    );

    let extracted = futures_executor::block_on(reader.extract_inline_image_attachments(&root(), "a.png then b.png", 4))
        .expect("both mentions promote");

    assert_eq!(extracted.text, "[Image #4] then [Image #5]");
    assert_eq!(
        extracted.images.iter().map(|image| image.id).collect::<Vec<_>>(),
        vec![4, 5]
    );
}

#[test]
fn trailing_sentence_punctuation_survives_the_promotion_it_is_not_part_of() {
    let reader = reader(MemoryFileSystem::new().with_bytes("/work/shot.png", PNG.to_vec()));

    let extracted =
        futures_executor::block_on(reader.extract_inline_image_attachments(&root(), "look at shot.png.", 1))
            .expect("the sentence keeps its full stop");

    assert_eq!(extracted.text, "look at [Image #1].");
}

#[test]
fn a_submission_of_nothing_but_whitespace_extracts_nothing() {
    let reader = reader(MemoryFileSystem::new());

    let extracted = futures_executor::block_on(reader.extract_inline_image_attachments(&root(), " \t\r\n", 1))
        .expect("whitespace is not a mention");

    assert_eq!(extracted.text, "");
    assert!(extracted.images.is_empty());
}

#[test]
fn a_link_where_an_image_belongs_is_not_admitted_as_a_vision_source() {
    let files = MemoryFileSystem::new()
        .with_bytes("/work/real.png", PNG.to_vec())
        .with_link("/work/link.png", "/work/real.png");
    let reader = reader(files);

    let failure = futures_executor::block_on(reader.open_vision_regular_file(Path::new("/work/link.png")))
        .expect_err("a link is not the file it points at");

    assert_eq!(failure, ImageUnreadableError::NotRegularFile);
}

#[test]
fn a_regular_file_is_admitted_with_the_identity_that_was_checked() {
    let reader = reader(MemoryFileSystem::new().with_bytes("/work/real.png", PNG.to_vec()));

    let admitted = futures_executor::block_on(reader.open_vision_regular_file(Path::new("/work/real.png")))
        .expect("a regular file is a vision source");

    assert_eq!(admitted.identity.kind, FileKind::File);
    assert_eq!(admitted.len, PNG.len() as u64);
}

#[test]
fn a_relative_path_is_refused_before_the_host_is_asked_anything() {
    let reader = reader(MemoryFileSystem::new());

    let failure = futures_executor::block_on(reader.open_vision_regular_file(Path::new("real.png")))
        .expect_err("a vision source is named absolutely");

    assert_eq!(failure, ImageUnreadableError::InvalidPath);
}
