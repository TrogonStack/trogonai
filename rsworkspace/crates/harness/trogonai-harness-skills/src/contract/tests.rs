use std::path::PathBuf;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

fn resolved_description(content: &[u8]) -> String {
    match resolve_metadata(parse_skill_file(content), "fallback") {
        SkillMetadataResult::Valid(metadata) => {
            let description = metadata.description();
            assert_eq!(metadata.description_len(), description.len());
            description.into_owned()
        }
        SkillMetadataResult::Invalid(cause) => {
            panic!("expected valid metadata, got {cause:?}")
        }
    }
}

fn assert_cause(content: &[u8], expected: InvalidMetadataCause) {
    assert_eq!(
        parse_skill_file(content).status,
        MetadataStatus::Invalid(expected),
        "unexpected status for {:?}",
        String::from_utf8_lossy(content)
    );
}

#[test]
fn parses_full_frontmatter() {
    let content = b"---\nname: my-skill\ndescription: Helps with testing\n---\n\n# My Skill\n\nDo the thing.";
    let parsed = parse_skill_file(content);
    assert_eq!(parsed.name, Some(&b"my-skill"[..]));
    assert_eq!(parsed.description, Some(&b"Helps with testing"[..]));
    assert_eq!(parsed.body, &b"# My Skill\n\nDo the thing."[..]);
}

#[test]
fn accepts_supported_description_block_forms() {
    let cases: [&[u8]; 3] = [
        b"---\nname: folded\ndescription: >\n  Fold this\n  onto one line.\n---\nBody",
        b"---\nname: folded-strip\ndescription: >-\n  Fold without\n  a trailing newline.\n---\nBody",
        b"---\nname: literal\ndescription: |\n  Keep this\n  on two lines.\n---\nBody",
    ];
    for content in cases {
        assert_eq!(parse_skill_file(content).status, MetadataStatus::Valid);
    }
}

#[test]
fn description_blocks_preserve_folded_literal_and_trailing_newline_semantics() {
    assert_eq!(
        resolved_description(
            b"---\nname: folded\ndescription: >\n  Fold this\n  onto one line.\n\n  Keep this paragraph.\n---\nBody"
        ),
        "Fold this onto one line.\n\nKeep this paragraph.\n"
    );
    assert_eq!(
        resolved_description(
            b"---\nname: folded-strip\ndescription: >-\n  Fold without\n  a trailing newline.\n---\nBody"
        ),
        "Fold without a trailing newline."
    );
    assert_eq!(
        resolved_description(b"---\nname: literal\ndescription: |\n  Keep this\n  on two lines.\n---\nBody"),
        "Keep this\non two lines.\n"
    );
    assert_eq!(
        resolved_description(b"---\r\nname: crlf\r\ndescription: |\r\n  first\r\n  second\r\n---\r\nBody"),
        "first\nsecond\n"
    );
    assert_eq!(
        resolved_description(b"---\nname: empty\ndescription: >\n\n---\nBody"),
        ""
    );
}

#[test]
fn description_blocks_return_to_top_level_metadata() {
    let valid = parse_skill_file(b"---\ndescription: >-\n  first\n    extra indent\nname: after-block\n---\nBody");
    assert_eq!(valid.status, MetadataStatus::Valid);
    assert_eq!(valid.name, Some(&b"after-block"[..]));
    assert_eq!(
        resolved_description(b"---\ndescription: >-\n  first\n    extra indent\nname: after-block\n---\nBody"),
        "first   extra indent"
    );
}

#[test]
fn description_blocks_reject_malformed_structure() {
    assert_cause(
        b"---\nname: unsupported\ndescription: >+\n  value\n---\n",
        InvalidMetadataCause::UnsupportedMultiline,
    );
    assert_cause(
        b"---\nname: >\n  block names stay invalid\n---\n",
        InvalidMetadataCause::UnsupportedMultiline,
    );
    assert_cause(
        b"---\nname: tabbed\ndescription: >\n\tvalue\n---\n",
        InvalidMetadataCause::UnsupportedMultiline,
    );
    assert_cause(
        b"---\nname: shallow\ndescription: >\n   first\n  smaller indent\n---\n",
        InvalidMetadataCause::UnsupportedMultiline,
    );
    assert_cause(
        b"---\nname: invalid-utf8\ndescription: >\n  bad\xff\n---\n",
        InvalidMetadataCause::InvalidUtf8,
    );
    assert_cause(
        b"---\nname: control\ndescription: >\n  bad\x01\n---\n",
        InvalidMetadataCause::ControlByte,
    );
}

#[test]
fn description_blocks_enforce_the_decoded_byte_limit() {
    let exact = "d".repeat(MAX_DESCRIPTION_BYTES);
    assert_eq!(
        parse_skill_file(format!("---\nname: exact\ndescription: >-\n  {exact}\n---\n").as_bytes()).status,
        MetadataStatus::Valid
    );
    assert_eq!(
        parse_skill_file(format!("---\nname: over\ndescription: >-\n  {exact}d\n---\n").as_bytes()).status,
        MetadataStatus::Invalid(InvalidMetadataCause::DescriptionTooLong)
    );
    let clipped = "d".repeat(MAX_DESCRIPTION_BYTES - 1);
    assert_eq!(
        parse_skill_file(format!("---\nname: clipped\ndescription: |\n  {clipped}\n---\n").as_bytes()).status,
        MetadataStatus::Valid
    );
}

#[test]
fn metadata_scanner_examines_malformed_and_late_delimiters_once() {
    let chunk_bytes = 16 * 1024;

    let mut malformed = vec![b'a'; 256 * 1024 + 37];
    let malformed_header = b"---\nname: linear\n";
    malformed[..malformed_header.len()].copy_from_slice(malformed_header);
    let mut malformed_scanner = SkillMetadataScanner::new(4);
    let mut malformed_end = 0;
    let mut malformed_found = false;
    while malformed_end < malformed.len() {
        malformed_end = (malformed_end + chunk_bytes).min(malformed.len());
        malformed_found = malformed_scanner.scan(&malformed[..malformed_end], malformed_end == malformed.len());
    }
    assert!(!malformed_found);
    assert_eq!(malformed_scanner.offset, malformed.len());

    let mut late = vec![b'b'; 256 * 1024 + 37];
    let late_header = b"---\nname: late\n";
    late[..late_header.len()].copy_from_slice(late_header);
    let tail = late.len() - 4;
    late[tail..].copy_from_slice(b"\n---");
    let mut late_scanner = SkillMetadataScanner::new(4);
    let mut late_end = 0;
    let mut late_found = false;
    while late_end < late.len() && !late_found {
        late_end = (late_end + chunk_bytes).min(late.len());
        late_found = late_scanner.scan(&late[..late_end], late_end == late.len());
    }
    assert!(late_found);
    assert_eq!(late_scanner.offset, late.len());
}

#[test]
fn a_file_without_frontmatter_is_all_body() {
    let content = b"# Just Markdown\n\nSome content.";
    let parsed = parse_skill_file(content);
    assert_eq!(parsed.status, MetadataStatus::NoFrontmatter);
    assert_eq!(parsed.name, None);
    assert_eq!(parsed.description, None);
    assert_eq!(parsed.body, &content[..]);
}

#[test]
fn partial_frontmatter_keeps_the_name_it_declared() {
    let parsed = parse_skill_file(b"---\nname: partial\n---\n\nBody here.");
    assert_eq!(parsed.status, MetadataStatus::Valid);
    assert_eq!(parsed.name, Some(&b"partial"[..]));
    assert_eq!(parsed.description, None);
    assert_eq!(parsed.body, &b"Body here."[..]);
}

#[test]
fn hard_metadata_field_bounds_are_enforced() {
    let valid_name = "n".repeat(MAX_NAME_BYTES);
    assert_eq!(
        parse_skill_file(format!("---\nname: {valid_name}\n---\n").as_bytes()).status,
        MetadataStatus::Valid
    );
    assert_eq!(
        parse_skill_file(format!("---\nname: {valid_name}n\n---\n").as_bytes()).status,
        MetadataStatus::Invalid(InvalidMetadataCause::NameTooLong)
    );

    let valid_description = "d".repeat(MAX_DESCRIPTION_BYTES);
    assert_eq!(
        parse_skill_file(format!("---\nname: valid\ndescription: {valid_description}\n---\n").as_bytes()).status,
        MetadataStatus::Valid
    );
    assert_eq!(
        parse_skill_file(format!("---\nname: valid\ndescription: {valid_description}d\n---\n").as_bytes()).status,
        MetadataStatus::Invalid(InvalidMetadataCause::DescriptionTooLong)
    );
}

#[test]
fn crlf_delimiters_and_simple_quotes_normalize() {
    let parsed =
        parse_skill_file(b"---\r\nname: \"windows-newline\"\r\ndescription: 'quoted description'\r\n---\r\nBody");
    assert_eq!(parsed.status, MetadataStatus::Valid);
    assert_eq!(parsed.name, Some(&b"windows-newline"[..]));
    assert_eq!(parsed.description, Some(&b"quoted description"[..]));
    assert_eq!(parsed.body, &b"Body"[..]);

    let mixed = parse_skill_file(b"---\r\nname: mixed-endings\ndescription: mixed\r\n---\nBody");
    assert_eq!(mixed.status, MetadataStatus::Valid);
    assert_eq!(mixed.name, Some(&b"mixed-endings"[..]));
    assert_eq!(mixed.description, Some(&b"mixed"[..]));
    assert_eq!(mixed.body, &b"Body"[..]);
}

#[test]
fn unknown_keys_and_colonless_lines_are_ignored() {
    let parsed = parse_skill_file(b"---\nignored\nname: known\nextra: value\ndescription: useful\n---\nBody");
    assert_eq!(parsed.name, Some(&b"known"[..]));
    assert_eq!(parsed.description, Some(&b"useful"[..]));
    assert_eq!(parsed.body, &b"Body"[..]);
}

#[test]
fn one_matching_pair_of_outer_quotes_is_removed() {
    let parsed = parse_skill_file(b"---\nname: \"quoted-name\"\ndescription: 'quoted description'\n---\nBody");
    assert_eq!(parsed.status, MetadataStatus::Valid);
    assert_eq!(parsed.name, Some(&b"quoted-name"[..]));
    assert_eq!(parsed.description, Some(&b"quoted description"[..]));
}

#[test]
fn resolve_metadata_gives_discovery_and_installation_one_validity_result() {
    let legacy = resolve_metadata(parse_skill_file(b"# Legacy\n"), "legacy");
    let SkillMetadataResult::Valid(legacy) = legacy else {
        panic!("a file without frontmatter is named by its directory");
    };
    assert_eq!(legacy.name(), "legacy");
    assert_eq!(legacy.description(), "");

    let valid = resolve_metadata(
        parse_skill_file(b"---\nname: review\ndescription: 'review helper'\n---\nbody"),
        "fallback",
    );
    let SkillMetadataResult::Valid(valid) = valid else {
        panic!("declared metadata is valid");
    };
    assert_eq!(valid.name(), "review");
    assert_eq!(valid.description(), "review helper");

    assert_eq!(
        resolve_metadata(
            parse_skill_file(b"---\nname: first\nname: second\n---\nbody"),
            "fallback"
        ),
        SkillMetadataResult::Invalid(InvalidMetadataCause::DuplicateRecognizedKey)
    );
    assert_eq!(
        resolve_metadata(parse_skill_file(b"# Legacy\n"), "../unsafe"),
        SkillMetadataResult::Invalid(InvalidMetadataCause::InvalidName)
    );
}

#[test]
fn an_exact_closing_delimiter_at_end_of_file_closes_the_frontmatter() {
    let parsed = parse_skill_file(b"---\nname: eof-close\n---");
    assert_eq!(parsed.status, MetadataStatus::Valid);
    assert_eq!(parsed.name, Some(&b"eof-close"[..]));
    assert_eq!(parsed.body, &b""[..]);
}

#[test]
fn invalid_recognized_metadata_is_classified() {
    struct Case {
        content: &'static [u8],
        cause: InvalidMetadataCause,
        expected_name: Option<&'static [u8]>,
    }
    let cases = [
        Case {
            content: b"---\nname: unclosed",
            cause: InvalidMetadataCause::MissingClosingDelimiter,
            expected_name: None,
        },
        Case {
            content: b"---\nname: prefixed-close\n---suffix\nBody",
            cause: InvalidMetadataCause::MissingClosingDelimiter,
            expected_name: None,
        },
        Case {
            content: b"---\nname: bare-cr-close\n---\r",
            cause: InvalidMetadataCause::MissingClosingDelimiter,
            expected_name: None,
        },
        Case {
            content: b"---\ndescription: missing name\n---\nBody",
            cause: InvalidMetadataCause::MissingName,
            expected_name: None,
        },
        Case {
            content: b"---\nname: \"\"\n---\nBody",
            cause: InvalidMetadataCause::MissingName,
            expected_name: Some(b""),
        },
        Case {
            content: b"---\nname: first\nname: second\n---\nBody",
            cause: InvalidMetadataCause::DuplicateRecognizedKey,
            expected_name: Some(b"second"),
        },
        Case {
            content: b"---\nname: ../unsafe\n---\nBody",
            cause: InvalidMetadataCause::InvalidName,
            expected_name: Some(b"../unsafe"),
        },
        Case {
            content: b"---\nname: \"unterminated\n---\nBody",
            cause: InvalidMetadataCause::MalformedQuote,
            expected_name: Some(b"\"unterminated"),
        },
        Case {
            content: b"---\nname: multiline\ndescription: |2\n---\nBody",
            cause: InvalidMetadataCause::UnsupportedMultiline,
            expected_name: Some(b"multiline"),
        },
        Case {
            content: b"---\nname: invalid\xff\n---\nBody",
            cause: InvalidMetadataCause::InvalidUtf8,
            expected_name: Some(b"invalid\xff"),
        },
        Case {
            content: b"---\nname: control\x01byte\n---\nBody",
            cause: InvalidMetadataCause::ControlByte,
            expected_name: Some(b"control\x01byte"),
        },
    ];

    for case in cases {
        let parsed = parse_skill_file(case.content);
        assert_eq!(parsed.status, MetadataStatus::Invalid(case.cause));
        assert_eq!(parsed.name, case.expected_name);
    }
}

#[test]
fn indented_continuations_for_recognized_metadata_are_rejected() {
    let cases: [&[u8]; 4] = [
        b"---\nname: workflow\n  continued name\ndescription: helper\n---\nBody",
        b"---\nname: workflow\ndescription: first line\n  continued description\n---\nBody",
        b"---\nname: workflow\ndescription: first line\n  continued: description\n---\nBody",
        b"---\nname: workflow\ndescription:\n  continued description\n---\nBody",
    ];
    for content in cases {
        assert_cause(content, InvalidMetadataCause::UnsupportedMultiline);
    }
}

fn assert_borrowed(input: &[u8], borrowed: &[u8]) {
    let input_start = input.as_ptr().addr();
    let borrowed_start = borrowed.as_ptr().addr();
    assert!(borrowed_start >= input_start);
    assert!(borrowed_start + borrowed.len() <= input_start + input.len());
}

fn next_byte(state: &mut u64) -> u8 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    const ALPHABET: &[u8] = b"-|>: \t\r\n\"'#adz\xff\x01";
    ALPHABET[(*state % ALPHABET.len() as u64) as usize]
}

#[test]
fn every_reported_slice_stays_inside_the_input() {
    const CORPUS: [&[u8]; 6] = [
        b"",
        b"plain body",
        b"---\nname: valid\n---\nbody",
        b"---\r\nname: \"valid\"\r\n---\r\nbody",
        b"---\nname: quoted\ndescription: 'single line'\n---\nbody",
        b"---\nname: block\ndescription: >-\n  first line\n  second line\n---\nbody",
    ];

    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    for seed in CORPUS {
        for round in 0_u32..256 {
            let mut input = seed.to_vec();
            let mutations = round % 8;
            for _ in 0..mutations {
                let byte = next_byte(&mut state);
                if input.is_empty() {
                    input.push(byte);
                    continue;
                }
                let at = (state as usize) % input.len();
                if state.is_multiple_of(3) {
                    input.insert(at, byte);
                } else {
                    input[at] = byte;
                }
            }
            if round.is_multiple_of(16) && !input.is_empty() {
                input.truncate((state as usize) % input.len());
            }

            let parsed = parse_skill_file(&input);
            assert_borrowed(&input, parsed.body);
            if let Some(name) = parsed.name {
                assert_borrowed(&input, name);
            }
            if let Some(description) = parsed.description {
                assert_borrowed(&input, description);
                if let Some(block) = parsed.description_block {
                    assert!(block.decoded_len() <= MAX_DESCRIPTION_BYTES);
                    assert_eq!(block.decode(description).len(), block.decoded_len());
                }
            }
        }
    }
}

#[test]
fn managed_skill_names_may_not_be_path_shapes() {
    assert!(validate_managed_skill_name(b"review").is_ok());
    for name in [&b""[..], b".", b"..", b"nested/name", b"nested\\name", b"/absolute"] {
        assert_eq!(validate_managed_skill_name(name), Err(InvalidSkillNameError));
    }
}

fn skill_file(contents: &str) -> (MemoryFileSystem, PathBuf) {
    let path = PathBuf::from("/w/skill/SKILL.md");
    (MemoryFileSystem::new().with_file(path.clone(), contents), path)
}

#[test]
fn a_bounded_read_returns_a_whole_small_file() {
    let (files, path) = skill_file("---\nname: small\n---\nBody");
    let content = block_on(read_metadata_prefix(&files, &path, 24)).expect("read");
    assert_eq!(content, b"---\nname: small\n---\nBody");
    assert_eq!(parse_skill_file(&content).name, Some(&b"small"[..]));
}

#[test]
fn a_bounded_read_refuses_frontmatter_that_never_closes() {
    let padding = "a".repeat(70 * 1024);
    let (files, path) = skill_file(&format!("---\nname: big\n{padding}"));
    let size = 14 + padding.len();
    assert!(matches!(
        block_on(read_metadata_prefix(&files, &path, size as u64)),
        Err(MetadataPrefixError::StreamTooLong)
    ));
}

#[test]
fn a_bounded_read_stops_at_the_frontmatter_of_a_long_file() {
    let body = "b".repeat(70 * 1024);
    let (files, path) = skill_file(&format!("---\nname: long\n---\n{body}"));
    let size = 20 + body.len();
    let content = block_on(read_metadata_prefix(&files, &path, size as u64)).expect("read");
    assert!(content.len() <= MAX_FRONTMATTER_BYTES + 1);
    assert_eq!(parse_skill_file(&content).name, Some(&b"long"[..]));
}

#[test]
fn a_file_without_frontmatter_needs_no_bound() {
    let body = "no frontmatter here".repeat(8 * 1024);
    let (files, path) = skill_file(&body);
    let content = block_on(read_metadata_prefix(&files, &path, body.len() as u64)).expect("read");
    assert_eq!(parse_skill_file(&content).status, MetadataStatus::NoFrontmatter);
}

#[test]
fn a_file_shorter_than_its_reported_size_is_refused() {
    let (files, path) = skill_file("---\nname: shrank\n---\n");
    assert!(matches!(
        block_on(read_metadata_prefix(&files, &path, 4096)),
        Err(MetadataPrefixError::UnexpectedEndOfFile)
    ));
}

#[test]
fn a_missing_file_reports_the_host_error() {
    let (files, _) = skill_file("---\nname: present\n---\n");
    assert!(matches!(
        block_on(read_metadata_prefix(&files, Path::new("/w/skill/MISSING.md"), 8)),
        Err(MetadataPrefixError::Read(FsError::NotFound(_)))
    ));
}

#[test]
fn skill_resource_defaulting_preserves_explicit_paths() {
    let cases: [(&str, Option<&str>); 6] = [
        ("null", None),
        ("empty", Some("")),
        ("main", Some("SKILL.md")),
        ("nested", Some("references/rules.md")),
        ("space", Some(" ")),
        ("outside", Some("../outside")),
    ];
    for (label, input) in cases {
        let expected = match input {
            None | Some("") => "SKILL.md",
            Some(path) => path,
        };
        assert_eq!(resource_path_or_main(input), expected, "{label}");
        assert_eq!(
            resource_path_or_main(Some(resource_path_or_main(input))),
            expected,
            "{label} round trip"
        );
    }
}

#[test]
fn skill_locations_preserve_exact_roots_and_reject_stale_namespaces() {
    let first = Path::new("/first");
    let second = Path::new("/second");
    let locations = SkillLocations {
        namespace: 19,
        roots: &[first, second],
    };
    assert_eq!(
        locations
            .resolve("skill:0000000000000013:1/review")
            .expect("second root"),
        PathBuf::from("/second/review")
    );
    assert!(matches!(
        locations.resolve("skill:0000000000000012:1/review"),
        Err(SkillLocationError::Stale)
    ));
    assert!(matches!(
        locations.resolve("skill:0000000000000013:2/review"),
        Err(SkillLocationError::Invalid)
    ));
    assert!(matches!(
        locations.resolve("skill:0000000000000013:0/../review"),
        Err(SkillLocationError::Invalid)
    ));
    assert!(matches!(
        locations.resolve("skill:0000000000000013:0/.."),
        Err(SkillLocationError::Invalid)
    ));
}

#[test]
fn skill_locations_decode_escaped_path_characters_without_permitting_traversal() {
    let root = Path::new("/root");
    let locations = SkillLocations {
        namespace: 1,
        roots: &[root],
    };
    assert_eq!(
        locations
            .resolve("skill:0000000000000001:0/review%26more")
            .expect("percent decode"),
        PathBuf::from("/root/review&more")
    );
    assert!(matches!(
        locations.resolve("skill:0000000000000001:0/%2e%2e"),
        Err(SkillLocationError::Invalid)
    ));
    assert!(matches!(
        locations.resolve("skill:0000000000000001:0/review%2fother"),
        Err(SkillLocationError::Invalid)
    ));
}

#[test]
fn a_plain_path_is_returned_unchanged() {
    let locations = SkillLocations::default();
    assert_eq!(
        locations.resolve("/skills/workflow").expect("passthrough"),
        PathBuf::from("/skills/workflow")
    );
}
