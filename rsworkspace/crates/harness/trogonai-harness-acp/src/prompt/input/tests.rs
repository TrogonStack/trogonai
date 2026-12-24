use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;
use agent_client_protocol_schema::v1::{ContentBlock, ResourceLink};

fn parse(files: &MemoryFileSystem, params: serde_json::Value) -> ParsedPromptInput {
    block_on(parse_prompt_input(files, Some(&params))).expect("valid prompt")
}

fn empty_fs() -> MemoryFileSystem {
    MemoryFileSystem::new()
}

/// Reads `params` as a version 2 client's `session/prompt`.
fn parse_v2(params: serde_json::Value) -> Result<ParsedPromptInput, PromptInputFailure> {
    block_on(parse_prompt_input_with_first_image_id(
        ProtocolVersion::V2,
        &empty_fs(),
        Some(&params),
        1,
    ))
}

#[test]
fn a_version_two_prompt_needs_a_content_block() {
    for params in [
        json!({"sessionId": "s1"}),
        json!({"sessionId": "s1", "prompt": []}),
        json!({"sessionId": "s1", "prompt": "hello"}),
    ] {
        assert_eq!(
            parse_v2(params.clone()).map(|parsed| parsed.text),
            Err(PromptInputFailure::EmptyPrompt),
            "{params}"
        );
    }
}

#[test]
fn a_version_one_prompt_with_no_block_is_refused_unless_it_continues_a_recovery() {
    for params in [
        json!({"sessionId": "s1"}),
        json!({"sessionId": "s1", "prompt": []}),
        json!({"sessionId": "s1", "prompt": "hello"}),
    ] {
        assert_eq!(
            block_on(parse_prompt_input(&empty_fs(), Some(&params))).map(|parsed| parsed.text),
            Err(PromptInputFailure::BlankPrompt),
            "{params}"
        );
    }
    assert_eq!(
        block_on(parse_prompt_input(&empty_fs(), None)).map(|parsed| parsed.text),
        Err(PromptInputFailure::BlankPrompt)
    );
    // A resume flag alone is no reason to read nothing as a message: with no
    // open turn to resume it would start a turn on nothing.
    let params = json!({"sessionId": "s1", "prompt": [], "_meta": {"trogonai": {"journalResume": true}}});
    assert_eq!(
        block_on(parse_prompt_input(&empty_fs(), Some(&params))).map(|parsed| parsed.text),
        Err(PromptInputFailure::BlankPrompt)
    );
    let params = json!({"sessionId": "s1", "prompt": [], "_meta": {"trogonai": {"continueRecovery": true}}});
    assert_eq!(parse(&empty_fs(), params).text, "");
}

#[test]
fn a_version_two_prompt_with_an_unadvertised_block_is_refused_rather_than_trimmed() {
    for block in [
        json!({"type": "audio", "data": "aGVsbG8=", "mimeType": "audio/wav"}),
        json!({"type": "_custom", "text": "x"}),
        json!({"text": "no type"}),
    ] {
        let params = json!({"sessionId": "s1", "prompt": [{"type": "text", "text": "hi"}, block]});
        assert_eq!(
            parse_v2(params.clone()).map(|parsed| parsed.text),
            Err(PromptInputFailure::UnadvertisedContent),
            "{params}"
        );
        // Version 1 skips the block and keeps the rest.
        assert_eq!(parse(&empty_fs(), params).text, "hi");
    }
}

#[test]
fn a_version_two_prompt_reads_every_advertised_block_as_version_one_does() {
    let params = json!({"sessionId": "s1", "prompt": [
        {"type": "text", "text": "Explain this."},
        {"type": "resource_link", "uri": "https://example.test/doc", "name": "doc"},
        {"type": "resource", "resource": {"uri": "https://example.test/a", "text": "body"}},
        {"type": "image", "data": "aGVsbG8=", "mimeType": "image/png"}
    ]});
    let read = parse_v2(params.clone()).expect("every block is advertised");
    let v1 = parse(&empty_fs(), params);
    assert_eq!(read.text, v1.text);
    assert_eq!(read.pending_images.len(), 1);
}

#[test]
fn a_text_block_becomes_the_message() {
    let parsed = parse(
        &empty_fs(),
        json!({"sessionId": "s1", "prompt": [{"type": "text", "text": "Hello world"}]}),
    );
    assert_eq!("Hello world", parsed.text);
}

#[test]
fn several_text_blocks_are_joined_by_newlines() {
    let parsed = parse(
        &empty_fs(),
        json!({"sessionId": "s1", "prompt": [
            {"type": "text", "text": "Hello"},
            {"type": "text", "text": "World"}
        ]}),
    );
    assert_eq!("Hello\nWorld", parsed.text);
}

#[test]
fn recovery_continuation_is_read_from_the_frames_own_metadata() {
    let parsed = parse(
        &empty_fs(),
        json!({"sessionId": "s1", "prompt": [], "_meta": {"trogonai": {"continueRecovery": true}}}),
    );
    assert!(parsed.continue_recovery);
    assert_eq!("", parsed.text);
}

#[test]
fn a_resume_says_whether_its_host_holds_the_turns_earlier_output() {
    let fresh = parse(
        &empty_fs(),
        json!({"sessionId": "s1", "prompt": [], "_meta": {"trogonai": {"continueRecovery": true, "freshOutput": true}}}),
    );
    assert!(fresh.continue_recovery && fresh.fresh_output);
    let kept = parse(
        &empty_fs(),
        json!({"sessionId": "s1", "prompt": [], "_meta": {"trogonai": {"continueRecovery": true}}}),
    );
    assert!(!kept.fresh_output);
}

#[test]
fn recovery_continuation_survives_a_frame_whose_prompt_is_not_an_array() {
    let parsed = parse(
        &empty_fs(),
        json!({"prompt": "not an array", "_meta": {"trogonai": {"continueRecovery": true}}}),
    );
    assert!(parsed.continue_recovery);
}

#[test]
fn an_image_block_becomes_a_pending_image_and_a_placeholder() {
    let params = json!({"sessionId": "s1", "prompt": [
        {"type": "text", "text": "Only text"},
        {"type": "image", "data": "aGVsbG8=", "mimeType": "image/png"}
    ]});
    let parsed = block_on(parse_prompt_input_with_first_image_id(
        ProtocolVersion::V1,
        &empty_fs(),
        Some(&params),
        7,
    ))
    .expect("a valid image block");
    assert_eq!("Only text\n[Image #7]", parsed.text);
    assert_eq!(1, parsed.pending_images.len());
    assert_eq!(7, parsed.pending_images[0].id);
    assert_eq!(b"hello".as_slice(), parsed.pending_images[0].bytes.as_slice());
    assert_eq!("image/png", parsed.pending_images[0].media_type);
}

#[test]
fn malformed_image_data_is_refused() {
    let params = json!({"sessionId": "s1", "prompt": [
        {"type": "image", "data": "not-base64", "mimeType": "image/png"}
    ]});
    assert!(matches!(
        block_on(parse_prompt_input(&empty_fs(), Some(&params))),
        Err(PromptInputFailure::InvalidPromptImage)
    ));
}

#[test]
fn empty_image_data_is_refused() {
    let params = json!({"sessionId": "s1", "prompt": [
        {"type": "image", "data": "", "mimeType": "image/png"}
    ]});
    assert!(matches!(
        block_on(parse_prompt_input(&empty_fs(), Some(&params))),
        Err(PromptInputFailure::InvalidPromptImage)
    ));
}

#[test]
fn an_oversized_image_is_withheld_while_a_readable_one_beside_it_is_still_captured() {
    let mut parsed = ParsedPromptInput::empty(false, false);
    parsed.pending_images.push(PendingPromptImage {
        id: 1,
        bytes: b"\x89PNG\r\n\x1a\ntrogonai-image-small".to_vec(),
        media_type: "image/png".to_owned(),
    });
    parsed.pending_images.push(PendingPromptImage {
        id: 2,
        bytes: vec![0u8; MAX_IMAGE_BYTES + 1],
        media_type: "image/png".to_owned(),
    });
    let snapshots = SnapshotDirectory::new(MemoryPrivateDir::new(), "(test)");

    block_on(parsed.capture_images(snapshots)).expect("the oversized image is withheld, not fatal");

    assert_eq!(1, parsed.images.len());
    assert_eq!(1, parsed.images[0].id);
    assert!(parsed.pending_images.is_empty());
    assert_eq!(1, parsed.omissions.len());
    assert_eq!(image_placeholder(2), parsed.omissions[0].source);
    assert_eq!(OmissionReason::Oversized, parsed.omissions[0].reason);
}

#[test]
fn a_local_resource_becomes_a_target_and_a_remote_one_becomes_an_omission() {
    let files = MemoryFileSystem::new().with_file("/w/Trogonai Project/src/main.rs", "fn main() {}");
    let local_uri = "file:///w/Trogonai%20Project/src/main.rs";
    let remote_uri = "https://example.test/reference.txt";
    let parsed = parse(
        &files,
        json!({"sessionId": "s1", "prompt": [
            {"type": "resource", "resource": {"uri": local_uri, "text": "local body"}},
            {"type": "resource", "resource": {"uri": remote_uri, "text": "remote body"}}
        ]}),
    );

    assert_eq!(
        format!("File: {local_uri}\nlocal body\nFile: {remote_uri}\nremote body"),
        parsed.text
    );
    assert_eq!(
        vec![ApplicableTarget {
            path: "/w/Trogonai Project/src/main.rs".to_owned(),
            kind: TargetEntryKind::File,
        }],
        parsed.targets
    );
    assert_eq!(
        vec![ContextOmissionInput {
            source: remote_uri.to_owned(),
            reason: OmissionReason::UnsafeTarget,
        }],
        parsed.omissions
    );
}

#[test]
fn a_resource_link_names_the_resource_to_the_model_and_targets_a_local_file() {
    let files = MemoryFileSystem::new().with_file("/w/project/src/main.rs", "fn main() {}");
    let local_uri = "file:///w/project/src/main.rs";
    let remote_uri = "https://example.test/reference.txt";
    let parsed = parse(
        &files,
        json!({"sessionId": "s1", "prompt": [
            {"type": "text", "text": "Explain this."},
            {"type": "resource_link", "uri": local_uri, "name": "main.rs"},
            {"type": "resource_link", "uri": remote_uri, "name": "reference",
             "description": "The design notes"}
        ]}),
    );

    assert_eq!(
        format!("Explain this.\nFile: {local_uri}\nFile: {remote_uri}\nThe design notes"),
        parsed.text
    );
    assert_eq!(
        vec![ApplicableTarget {
            path: "/w/project/src/main.rs".to_owned(),
            kind: TargetEntryKind::File,
        }],
        parsed.targets
    );
    assert_eq!(
        vec![ContextOmissionInput {
            source: remote_uri.to_owned(),
            reason: OmissionReason::UnsafeTarget,
        }],
        parsed.omissions
    );
}

#[test]
fn a_resource_link_with_no_uri_contributes_nothing() {
    let parsed = parse(
        &empty_fs(),
        json!({"prompt": [
            {"type": "text", "text": "hi"},
            {"type": "resource_link", "name": "nameless"},
            {"type": "resource_link", "uri": "", "name": "empty"}
        ]}),
    );
    assert_eq!("hi", parsed.text);
    assert!(parsed.targets.is_empty());
    assert!(parsed.omissions.is_empty());
}

#[test]
fn a_resource_link_written_by_the_upstream_schema_type_is_read() {
    let files = MemoryFileSystem::new().with_file("/w/notes.md", "notes");
    let block = serde_json::to_value(ContentBlock::ResourceLink(ResourceLink::new(
        "notes.md",
        "file:///w/notes.md",
    )))
    .expect("the upstream block serialises");
    let parsed = parse(&files, json!({"sessionId": "s1", "prompt": [block]}));

    assert_eq!("File: file:///w/notes.md", parsed.text);
    assert_eq!(
        vec![ApplicableTarget {
            path: "/w/notes.md".to_owned(),
            kind: TargetEntryKind::File,
        }],
        parsed.targets
    );
}

#[test]
fn an_unsafe_file_uri_is_omitted_without_losing_the_text_it_carried() {
    let files = MemoryFileSystem::new().with_file("/tmp/file.txt", "body");
    for uri in [
        "file://remote.example/tmp/file.txt",
        "file:relative.txt",
        "file:///tmp/../secret.txt",
        "file:///tmp/%00secret.txt",
        "file:///tmp/file.txt?revision=1",
        "file:///tmp/file.txt#fragment",
    ] {
        let parsed = parse(
            &files,
            json!({"sessionId": "s1", "prompt": [
                {"type": "resource", "resource": {"uri": uri, "text": "embedded text"}}
            ]}),
        );
        assert!(parsed.text.ends_with("embedded text"), "{uri}");
        assert!(parsed.targets.is_empty(), "{uri}");
        assert_eq!(
            vec![ContextOmissionInput {
                source: uri.to_owned(),
                reason: OmissionReason::UnsafeTarget,
            }],
            parsed.omissions,
            "{uri}"
        );
    }
}

#[test]
fn a_missing_local_file_is_an_omission_rather_than_a_target() {
    let parsed = parse(
        &empty_fs(),
        json!({"prompt": [{"type": "resource", "resource": {"uri": "file:///w/gone.txt"}}]}),
    );
    assert!(parsed.targets.is_empty());
    assert_eq!(1, parsed.omissions.len());
}

#[test]
fn a_resource_with_no_uri_records_nothing_and_still_contributes_its_text() {
    let parsed = parse(
        &empty_fs(),
        json!({"prompt": [{"type": "resource", "resource": {"text": "just text"}}]}),
    );
    assert_eq!("just text", parsed.text);
    assert!(parsed.omissions.is_empty());
    assert!(parsed.targets.is_empty());
}

#[test]
fn omission_records_stop_at_the_cap_and_the_rest_become_a_summary() {
    let blocks: Vec<serde_json::Value> = std::iter::once(json!({"type": "text", "text": "hello"}))
        .chain((0..128).map(|index| {
            json!({"type": "resource", "resource": {
                "uri": format!("https://example.test/resource/{index}")
            }})
        }))
        .collect();
    let parsed = parse(&empty_fs(), json!({"sessionId": "s1", "prompt": blocks}));

    assert_eq!(ProviderLimits::PROJECT_OMISSION_RECORDS, parsed.omissions.len());
    assert_eq!("https://example.test/resource/0", parsed.omissions[0].source);
    assert!(parsed.omissions[parsed.omissions.len() - 1].source.contains("/31"));
    let summary = parsed.omission_summary.expect("more than the cap arrived");
    assert_eq!(96, summary.omitted_count);
    assert_eq!(96, summary.reason_counts[OmissionReason::UnsafeTarget.index()]);
    assert_ne!([0u8; 32], summary.digest);
}

#[test]
fn the_same_unreadable_uri_twice_is_recorded_once() {
    let parsed = parse(
        &empty_fs(),
        json!({"prompt": [
            {"type": "resource", "resource": {"uri": "https://example.test/a"}},
            {"type": "resource", "resource": {"uri": "https://example.test/a"}}
        ]}),
    );
    assert_eq!(1, parsed.omissions.len());
    assert_eq!(None, parsed.omission_summary);
}

#[test]
fn a_symlinked_target_resolves_to_the_file_it_names() {
    let files = MemoryFileSystem::new()
        .with_file("/w/real.txt", "hello")
        .with_link("/w/alias.txt", "real.txt");
    assert_eq!(
        Some("/w/real.txt".to_owned()),
        block_on(local_file_target_path(&files, "file:///w/alias.txt"))
    );
}

#[test]
fn a_percent_escape_that_is_not_two_hex_digits_names_no_local_file() {
    for uri in [
        "file:///tmp/%+5.txt",
        "file:///tmp/%zz.txt",
        "file:///tmp/%2",
        "file:///tmp/%",
    ] {
        assert_eq!(None, LocalFileUriPath::parse(uri), "{uri}");
    }
}

#[test]
fn an_encoded_separator_is_decoded_before_the_escape_check_runs() {
    assert_eq!(None, LocalFileUriPath::parse("file:///tmp/%2E%2E/secret"));
    assert_eq!(
        Some("/tmp/a b".to_owned()),
        LocalFileUriPath::parse("file:///tmp/a%20b").map(|path| path.as_str().to_owned())
    );
}

#[test]
fn a_uri_with_no_scheme_separator_names_no_local_file() {
    assert_eq!(None, LocalFileUriPath::parse("/tmp/file.txt"));
    assert_eq!(None, LocalFileUriPath::parse("FILE:relative"));
    assert_eq!(
        Some("/tmp/file.txt".to_owned()),
        LocalFileUriPath::parse("FILE:///tmp/file.txt").map(|path| path.as_str().to_owned())
    );
}

#[test]
fn a_prompt_of_only_blank_text_is_refused_in_both_versions() {
    for blocks in [
        json!([{"type": "text", "text": "   "}]),
        json!([{"type": "text", "text": ""}, {"type": "text", "text": "\n\t"}]),
        json!([{"type": "text"}]),
    ] {
        let params = json!({"sessionId": "s1", "prompt": blocks});
        assert_eq!(
            parse_v2(params.clone()).map(|parsed| parsed.text),
            Err(PromptInputFailure::BlankPrompt),
            "{params}"
        );
        assert_eq!(
            block_on(parse_prompt_input(&empty_fs(), Some(&params))).map(|parsed| parsed.text),
            Err(PromptInputFailure::BlankPrompt),
            "{params}"
        );
    }
}

#[test]
fn blank_text_beside_an_image_resource_or_link_is_still_a_prompt() {
    for other in [
        json!({"type": "image", "data": "aGVsbG8=", "mimeType": "image/png"}),
        json!({"type": "resource", "resource": {"uri": "https://example.test/a", "text": "body"}}),
        json!({"type": "resource", "resource": {"uri": "https://example.test/a", "blob": "aGVsbG8="}}),
        json!({"type": "resource_link", "uri": "https://example.test/doc", "name": "doc"}),
    ] {
        let params = json!({"sessionId": "s1", "prompt": [{"type": "text", "text": "  "}, other]});
        assert!(parse_v2(params.clone()).is_ok(), "{params}");
        assert!(
            block_on(parse_prompt_input(&empty_fs(), Some(&params))).is_ok(),
            "{params}"
        );
    }
}

#[test]
fn a_recovery_continuation_with_blank_text_is_still_read() {
    let parsed = parse(
        &empty_fs(),
        json!({"sessionId": "s1", "prompt": [{"type": "text", "text": " "}], "_meta": {"trogonai": {"continueRecovery": true}}}),
    );
    assert!(parsed.continue_recovery);
}
