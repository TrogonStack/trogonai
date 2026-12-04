use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::history::AssistantHistoryTurn;

use super::*;

fn session_dir() -> (std::sync::Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let store = PrivateStore::new(dir.clone());
    (dir, store)
}

fn assistant_turn(text: &str) -> HistoryTurn {
    assistant_turn_with_images(text, Vec::new())
}

fn assistant_turn_with_images(text: &str, images: Vec<ImageAttachment>) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new(text).with_images(images),
        "reply",
    )))
}

fn an_image() -> ImageAttachment {
    ImageAttachment {
        id: 0,
        path: "/tmp/image.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

#[test]
fn a_session_is_called_after_the_first_line_of_the_first_thing_asked() {
    let history = [assistant_turn(
        "one two three four five six seven eight nine ten\nsecond line kept\nthird line dropped",
    )];

    let metadata = DisplayMetadata::derive_from_history(&history);

    assert!(metadata.is_present());
    assert_eq!(metadata.title(), "one two three four five six seven eight");
    assert_eq!(
        metadata.preview(),
        Some("one two three four five six seven eight nine ten\nsecond line kept")
    );
}

#[test]
fn a_title_that_is_one_long_word_is_still_cut_to_length() {
    let history = [assistant_turn(&"x".repeat(512))];

    let metadata = DisplayMetadata::derive_from_history(&history);

    assert_eq!(metadata.title().len(), MAX_TITLE_BYTES);
}

#[test]
fn a_title_is_never_cut_through_the_middle_of_a_character() {
    let history = [assistant_turn(&format!("a{}", "é".repeat(512)))];

    let metadata = DisplayMetadata::derive_from_history(&history);

    assert_eq!(metadata.title().len(), MAX_TITLE_BYTES - 1);
    assert!(metadata.title().starts_with('a'));
    assert!(metadata.title()[1..].chars().all(|part| part == 'é'));
}

#[test]
fn a_session_nobody_has_said_anything_in_is_not_a_session_anybody_named() {
    let metadata = DisplayMetadata::derive_from_history(&[]);

    assert!(!metadata.is_present());
    assert_eq!(metadata.title(), FALLBACK_TITLE);
    assert_eq!(metadata.preview(), None);
}

#[test]
fn a_session_whose_turns_hold_no_prompt_is_still_unnamed() {
    let history = [assistant_turn("   \n\t")];

    let metadata = DisplayMetadata::derive_from_history(&history);

    assert!(!metadata.is_present());
    assert_eq!(metadata.title(), FALLBACK_TITLE);
    assert_eq!(metadata.preview(), None);
}

#[test]
fn a_session_opened_with_a_command_is_named_after_the_first_real_prompt() {
    let history = [assistant_turn("/resume"), assistant_turn("real prompt title")];

    let metadata = DisplayMetadata::derive_from_history(&history);

    assert_eq!(metadata.title(), "real prompt title");
}

#[test]
fn a_command_that_runs_over_two_lines_is_a_prompt_like_any_other() {
    let history = [assistant_turn("/plan\nwith more to say")];

    let metadata = DisplayMetadata::derive_from_history(&history);

    assert_eq!(metadata.title(), "/plan");
}

#[test]
fn a_session_opened_with_only_pictures_says_so() {
    let history = [assistant_turn_with_images("", vec![an_image()])];

    let metadata = DisplayMetadata::derive_from_history(&history);

    assert!(metadata.is_present());
    assert_eq!(metadata.title(), IMAGE_TITLE);
    assert_eq!(metadata.preview(), None);
}

#[test]
fn canonical_image_placeholders_are_image_only_syntax() {
    let first = ImageAttachment {
        id: 7,
        path: "/tmp/first.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    };
    let second = ImageAttachment {
        id: 9,
        path: "/tmp/second.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    };

    let image_only = [assistant_turn_with_images(
        "[Image #7]\n[Image #9]",
        vec![first.clone(), second],
    )];
    let image_metadata = DisplayMetadata::derive_from_history(&image_only);
    assert_eq!(image_metadata.title(), IMAGE_TITLE);
    assert_eq!(image_metadata.preview(), None);

    let mixed = [assistant_turn_with_images("Describe [Image #7]", vec![first.clone()])];
    let mixed_metadata = DisplayMetadata::derive_from_history(&mixed);
    assert_eq!(mixed_metadata.title(), "Describe [Image #7]");

    let mismatched = [assistant_turn_with_images("[Image #8]", vec![first])];
    let mismatched_metadata = DisplayMetadata::derive_from_history(&mismatched);
    assert_eq!(mismatched_metadata.title(), "[Image #8]");
}

#[test]
fn a_sidecar_comes_back_saying_what_it_was_written_saying() {
    let source = DisplayMetadata::Present {
        title: "Plan release notes".to_owned(),
        preview: Some("Plan release notes\nship checklist".to_owned()),
        origin_workspace_root: Some("/tmp/origin".to_owned()),
    };

    let bytes = source.encode_sidecar().expect("the sidecar is small");
    let decoded = DisplayMetadata::decode_sidecar(bytes.as_bytes()).expect("it reads back");

    assert_eq!(decoded, source);
}

#[test]
fn a_sidecar_for_a_session_nobody_named_still_says_what_to_call_it() {
    let bytes = DisplayMetadata::Missing.encode_sidecar().expect("the sidecar is small");

    assert_eq!(
        bytes,
        r#"{"schema_version":1,"title":"Untitled session","preview":null,"origin_workspace_root":null}"#
    );
}

#[test]
fn fallback_text_can_be_a_usable_derived_title() {
    let metadata = DisplayMetadata::decode_sidecar(
        br#"{"schema_version":1,"title":"Untitled session","preview":null,"origin_workspace_root":null}"#,
    )
    .expect("the legacy placeholder sidecar is readable");

    assert!(metadata.is_present());
    assert!(metadata.has_usable_title());
}

#[test]
fn a_sidecar_nobody_can_read_leaves_the_session_showing_as_unnamed() {
    let fallback = DisplayMetadata::decode_sidecar_or_fallback(br#"{"schema_version":1,"title":42}"#);

    assert!(!fallback.is_present());
    assert_eq!(fallback.title(), FALLBACK_TITLE);
    assert_eq!(fallback.preview(), None);
}

#[test]
fn a_sidecar_written_by_a_later_trogonai_is_refused_rather_than_guessed_at() {
    let bytes = br#"{"schema_version":2,"title":"t","preview":null,"origin_workspace_root":null}"#;

    assert_eq!(DisplayMetadata::decode_sidecar(bytes), Err(InvalidSidecarError));
}

#[test]
fn a_sidecar_that_names_the_session_nothing_is_refused() {
    let bytes = br#"{"schema_version":1,"title":"","preview":null,"origin_workspace_root":null}"#;

    assert_eq!(DisplayMetadata::decode_sidecar(bytes), Err(InvalidSidecarError));
}

#[test]
fn a_sidecar_that_leaves_out_the_preview_entirely_is_refused() {
    let bytes = br#"{"schema_version":1,"title":"t","origin_workspace_root":null}"#;

    assert_eq!(DisplayMetadata::decode_sidecar(bytes), Err(InvalidSidecarError));
}

#[test]
fn a_sidecar_larger_than_one_may_be_is_refused_before_it_is_parsed() {
    let mut bytes = br#"{"schema_version":1,"title":""#.to_vec();
    bytes.extend(std::iter::repeat_n(b'x', MAX_SIDECAR_BYTES));
    bytes.extend_from_slice(br#"","preview":null,"origin_workspace_root":null}"#);

    assert_eq!(DisplayMetadata::decode_sidecar(&bytes), Err(InvalidSidecarError));
}

#[test]
fn what_a_session_is_called_survives_being_written_down() {
    let (_dir, store) = session_dir();
    let metadata = DisplayMetadata::derive_from_history(&[assistant_turn("plan the port")]);

    block_on(metadata.write_sidecar(&store)).expect("a session directory takes its sidecar");

    assert_eq!(
        block_on(DisplayMetadata::read_sidecar_or_fallback(&store)).expect("a directory that answers"),
        metadata
    );
}

#[test]
fn a_session_nobody_has_named_yet_reads_as_unnamed() {
    let (_dir, store) = session_dir();

    assert_eq!(
        block_on(DisplayMetadata::read_sidecar_or_fallback(&store)).expect("a directory that answers"),
        DisplayMetadata::Missing
    );
}

#[test]
fn a_sidecar_somebody_corrupted_does_not_take_the_listing_down() {
    let (dir, store) = session_dir();
    dir.put_file(SIDECAR_FILE, b"{not json".to_vec(), Mode::PRIVATE_FILE);

    assert_eq!(
        block_on(DisplayMetadata::read_sidecar_or_fallback(&store)).expect("a directory that answers"),
        DisplayMetadata::Missing
    );
}

#[test]
fn a_link_standing_where_the_sidecar_was_is_not_followed() {
    let (dir, store) = session_dir();
    dir.put_symlink(SIDECAR_FILE);

    assert_eq!(
        block_on(DisplayMetadata::read_sidecar_or_fallback(&store)).expect("a directory that answers"),
        DisplayMetadata::Missing
    );
}

#[test]
fn a_directory_that_will_not_take_the_sidecar_says_so() {
    let (dir, store) = session_dir();
    dir.faults().fail_rename();
    let metadata = DisplayMetadata::derive_from_history(&[assistant_turn("plan the port")]);

    assert!(matches!(
        block_on(metadata.write_sidecar(&store)),
        Err(WriteSidecarError::Durable(_))
    ));
}
