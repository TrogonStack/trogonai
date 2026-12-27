use std::path::Path;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_text::base64;
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;
use crate::output_shape::{PI_MAX_BYTES, PI_MAX_LINES};

fn context(files: MemoryFileSystem) -> ToolContext {
    ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![Path::new("/w").to_path_buf()],
        home: None,
        tool_result_store: None,
    }
}

fn read_with(shape: OutputShape, files: MemoryFileSystem, arguments: Value) -> Result<ToolOutcome, ToolError> {
    block_on(ReadTool::new(shape).call(arguments, &context(files)))
}

fn read(files: MemoryFileSystem, arguments: Value) -> Result<ToolOutcome, ToolError> {
    read_with(OutputShape::pi(), files, arguments)
}

fn numbered(count: usize) -> String {
    (1..=count).map(|line| format!("line {line}\n")).collect()
}

fn png_1x1() -> Vec<u8> {
    // A 1x1 PNG, used as a real image payload rather than a signature stub.
    vec![
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00,
        0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d,
        0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ]
}

fn jpeg_stub() -> Vec<u8> {
    vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00]
}

fn gif_stub() -> Vec<u8> {
    b"GIF89a\x01\x00\x01\x00\x00\x00\x00".to_vec()
}

fn webp_stub() -> Vec<u8> {
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(b"WEBPVP8 ");
    bytes.extend_from_slice(&[0; 8]);
    bytes
}

fn bmp_stub() -> Vec<u8> {
    let mut bytes = vec![0; 26];
    bytes[0] = b'B';
    bytes[1] = b'M';
    bytes[2..6].copy_from_slice(&27u32.to_le_bytes());
    bytes[10..14].copy_from_slice(&26u32.to_le_bytes());
    bytes.push(0);
    bytes[14..18].copy_from_slice(&12u32.to_le_bytes());
    bytes[18..20].copy_from_slice(&1u16.to_le_bytes());
    bytes[20..22].copy_from_slice(&1u16.to_le_bytes());
    bytes[22..24].copy_from_slice(&1u16.to_le_bytes());
    bytes[24..26].copy_from_slice(&24u16.to_le_bytes());
    bytes
}

#[test]
fn a_whole_file_comes_back_as_written() {
    let files = MemoryFileSystem::new().with_file("/w/notes.txt", "one\ntwo\n");

    let outcome = read(files, json!({"path": "notes.txt"})).expect("read");

    assert!(!outcome.is_error);
    assert_eq!(outcome.content, "one\ntwo\n");
    assert!(outcome.images.is_empty());
}

#[test]
fn an_offset_and_limit_select_lines_and_say_where_to_read_on() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", numbered(10));

    let outcome = read(files, json!({"path": "n.txt", "offset": 3, "limit": 2})).expect("read");

    assert_eq!(
        outcome.content,
        "line 3\nline 4\n\n[7 more lines in file. Use offset=5 to continue.]"
    );
}

#[test]
fn a_limit_past_the_end_stops_at_the_end_with_no_note() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", numbered(3));

    let outcome = read(files, json!({"path": "n.txt", "offset": 2, "limit": 50})).expect("read");

    assert_eq!(outcome.content, "line 2\nline 3\n");
}

#[test]
fn a_long_read_keeps_its_first_lines_and_names_the_offset_to_continue() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", numbered(2_005));

    let outcome = read(files, json!({"path": "n.txt"})).expect("read");

    assert!(
        outcome.content.starts_with("line 1\nline 2\n"),
        "{}",
        &outcome.content[..outcome.content.len().min(40)]
    );
    assert!(
        !outcome.content.contains("line 2005\n"),
        "a long read keeps the head, not the tail"
    );
    assert!(
        outcome
            .content
            .contains("[Showing lines 1-2000 of 2006. Use offset=2001 to continue.]"),
        "{}",
        &outcome.content[outcome.content.len().saturating_sub(80)..]
    );
}

#[test]
fn a_long_read_is_independent_of_the_bash_tail_shape() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", numbered(2_005));

    let pi = read_with(OutputShape::pi(), files.clone(), json!({"path": "n.txt"})).expect("pi");
    let freehand = read_with(OutputShape::freehand(), files, json!({"path": "n.txt"})).expect("freehand");

    assert_eq!(pi.content, freehand.content);
    assert!(pi.content.starts_with("line 1\n"));
    assert!(!pi.content.contains("[5 lines and"));
}

#[test]
fn a_byte_limit_keeps_complete_leading_lines() {
    let line = format!("{}\n", "a".repeat(600));
    let text = line.repeat(100);
    let files = MemoryFileSystem::new().with_file("/w/wide.txt", text);

    let outcome = read(files, json!({"path": "wide.txt"})).expect("read");

    let body = outcome.content.split("\n\n[Showing lines ").next().expect("body");
    assert!(body.len() <= PI_MAX_BYTES, "{}", body.len());
    assert!(body.starts_with(&"a".repeat(600)));
    assert!(
        outcome.content.contains("(50.0KB limit). Use offset="),
        "{}",
        &outcome.content[outcome.content.len().saturating_sub(90)..]
    );
    assert!(!outcome.content.contains(&"a".repeat(600).repeat(100)));
}

#[test]
fn a_unicode_byte_limit_never_splits_a_character() {
    let line = format!("{}\n", "é".repeat(3_000));
    let text = line.repeat(20);
    let files = MemoryFileSystem::new().with_file("/w/uni.txt", text);

    let outcome = read(files, json!({"path": "uni.txt"})).expect("read");

    let body = outcome.content.split("\n\n[Showing lines ").next().expect("body");
    assert!(std::str::from_utf8(body.as_bytes()).is_ok());
    assert!(body.chars().all(|ch| ch == 'é' || ch == '\n'));
    assert!(body.len() <= PI_MAX_BYTES);
    assert!(outcome.content.contains("Use offset="));
}

#[test]
fn a_line_limit_stops_at_complete_lines() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", numbered(PI_MAX_LINES + 3));

    let outcome = read(files, json!({"path": "n.txt"})).expect("read");

    assert!(outcome.content.starts_with("line 1\n"));
    assert!(!outcome.content.contains(&format!("line {}\n", PI_MAX_LINES + 1)));
    assert!(outcome.content.contains("Use offset=2001 to continue."));
}

#[test]
fn pi_partial_line_sizes_round_exact_decimal_ties_up_on_read() {
    for (bytes, size) in [(51_456, "50.3KB"), (1_310_720, "1.3MB")] {
        let files = MemoryFileSystem::new().with_file("/w/long.txt", "x".repeat(bytes));
        let outcome = read(files, json!({"path": "long.txt"})).expect("read");
        assert!(
            outcome.content.starts_with(&format!("[Line 1 is {size},")),
            "{}",
            outcome.content
        );
    }
}

#[test]
fn a_first_line_over_the_byte_limit_is_refused_with_a_recovery() {
    let line = "x".repeat(PI_MAX_BYTES + 1);
    let files = MemoryFileSystem::new().with_file("/w/long.txt", format!("{line}\nrest\n"));

    let outcome = read(files, json!({"path": "long.txt"})).expect("read");

    assert!(outcome.content.contains("Line 1 is"), "{}", outcome.content);
    assert!(outcome.content.contains("exceeds 50.0KB limit"), "{}", outcome.content);
    assert!(outcome.content.contains("sed -n '1p'"), "{}", outcome.content);
    assert!(!outcome.content.contains("rest"));
}

#[test]
fn a_first_line_over_the_byte_limit_at_an_offset_names_that_line() {
    let prefix = "ok\n";
    let line = "y".repeat(PI_MAX_BYTES + 1);
    let files = MemoryFileSystem::new().with_file("/w/long.txt", format!("{prefix}{line}\n"));

    let outcome = read(files, json!({"path": "long.txt", "offset": 2})).expect("read");

    assert!(outcome.content.contains("Line 2 is"), "{}", outcome.content);
    assert!(outcome.content.contains("sed -n '2p'"), "{}", outcome.content);
}

#[test]
fn an_offset_past_the_end_is_refused_with_the_line_count() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", numbered(2));

    let error = read(files, json!({"path": "n.txt", "offset": 4})).expect_err("past the end");

    assert_eq!(
        error.to_string(),
        "invalid arguments: `offset` 4 is past the end of n.txt, which has 3 lines"
    );
}

#[test]
fn an_offset_on_the_trailing_empty_line_returns_empty_text() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", numbered(2));

    let outcome = read(files, json!({"path": "n.txt", "offset": 3})).expect("read");

    assert_eq!(outcome.content, "");
}

#[test]
fn an_empty_file_returns_empty_text() {
    let files = MemoryFileSystem::new().with_file("/w/empty.txt", "");

    let outcome = read(files, json!({"path": "empty.txt"})).expect("read");

    assert_eq!(outcome.content, "");
}

#[test]
fn a_missing_file_names_the_path_it_was_given() {
    let error = read(MemoryFileSystem::new(), json!({"path": "gone.txt"})).expect_err("missing");

    assert_eq!(error.to_string(), "gone.txt does not exist");
}

#[test]
fn a_file_outside_the_workspace_is_refused() {
    let files = MemoryFileSystem::new().with_file("/etc/passwd", "root\n");

    let error = read(files, json!({"path": "../etc/passwd"})).expect_err("outside");

    assert_eq!(
        error.to_string(),
        "invalid arguments: ../etc/passwd is outside the workspace"
    );
}

#[test]
fn bytes_that_are_not_text_are_refused() {
    let files = MemoryFileSystem::new().with_bytes("/w/blob", vec![0xff, 0xfe, 0x00]);

    let error = read(files, json!({"path": "blob"})).expect_err("binary");

    assert_eq!(error.to_string(), "blob is not UTF-8 text; look into it with bash");
}

#[test]
fn a_png_is_returned_as_an_image_block() {
    let png = png_1x1();
    let files = MemoryFileSystem::new().with_bytes("/w/shot.png", png.clone());

    let outcome = read(files, json!({"path": "shot.png"})).expect("read");

    assert_eq!(outcome.content, "Read image file [image/png]");
    assert_eq!(outcome.images.len(), 1);
    assert_eq!(outcome.images[0].mime_type, "image/png");
    assert_eq!(base64::decode(&outcome.images[0].data).expect("image data"), png);
}

#[test]
fn jpeg_gif_and_webp_are_returned_as_image_blocks() {
    for (name, bytes, mime) in [
        ("shot.jpg", jpeg_stub(), "image/jpeg"),
        ("shot.gif", gif_stub(), "image/gif"),
        ("shot.webp", webp_stub(), "image/webp"),
    ] {
        let files = MemoryFileSystem::new().with_bytes(format!("/w/{name}"), bytes.clone());
        let outcome = read(files, json!({"path": name})).expect(name);
        assert_eq!(outcome.content, format!("Read image file [{mime}]"));
        assert_eq!(outcome.images.len(), 1);
        assert_eq!(outcome.images[0].mime_type, mime);
        assert_eq!(base64::decode(&outcome.images[0].data).expect("image data"), bytes);
    }
}

#[test]
fn a_malformed_bmp_header_is_refused_as_binary() {
    let mut bytes = bmp_stub();
    bytes[14..18].copy_from_slice(&u32::MAX.to_le_bytes());
    let files = MemoryFileSystem::new().with_bytes("/w/broken.bmp", bytes);

    let error = read(files, json!({"path": "broken.bmp"})).expect_err("invalid image");
    assert!(matches!(error, ToolError::Failed(_)));
}

fn read_pi_bmp(bytes: Vec<u8>) -> ToolOutcome {
    let files = MemoryFileSystem::new().with_bytes("/w/shot.bmp", bytes);
    block_on(ReadTool::presented(ReadPresentation::Pi).call(json!({"path": "shot.bmp"}), &context(files)))
        .expect("read")
}

#[test]
fn pi_converts_a_bmp_to_an_inline_png_and_preserves_the_pixel() {
    let mut bytes = bmp_stub();
    bytes[2..6].copy_from_slice(&30u32.to_le_bytes());
    bytes[26] = 3;
    bytes.extend_from_slice(&[2, 1, 0]);
    let shared = MemoryFileSystem::new().with_bytes("/w/shot.bmp", bytes.clone());
    assert!(
        read(shared, json!({"path": "shot.bmp"}))
            .expect("read")
            .images
            .is_empty()
    );

    let outcome = read_pi_bmp(bytes);
    assert_eq!(
        outcome.content,
        "Read image file [image/png]\n[Image converted from image/bmp to image/png.]"
    );
    assert_eq!(outcome.images.len(), 1);
    assert_eq!(outcome.images[0].mime_type, "image/png");
    let png = base64::decode(&outcome.images[0].data).expect("image data");
    let decoded = ::image::load_from_memory_with_format(&png, ::image::ImageFormat::Png).expect("png");
    assert_eq!(decoded.to_rgb8().as_raw(), &[1, 2, 3]);
}

#[test]
fn pi_omits_truncated_bmp_data_and_bitmaps_that_expand_past_the_read_cap() {
    // A one-bit 4096 x 2048 bitmap occupies 1 MiB on disk and 24 MiB as RGB.
    let mut large = bmp_stub();
    let size = 32u32 + 1024 * 1024;
    large[2..6].copy_from_slice(&size.to_le_bytes());
    large[10..14].copy_from_slice(&32u32.to_le_bytes());
    large[18..20].copy_from_slice(&4096u16.to_le_bytes());
    large[20..22].copy_from_slice(&2048u16.to_le_bytes());
    large[24..26].copy_from_slice(&1u16.to_le_bytes());
    large.resize(usize::try_from(size).expect("test bitmap size"), 0);
    for bytes in [bmp_stub(), large] {
        let outcome = read_pi_bmp(bytes);
        assert!(outcome.images.is_empty());
        assert!(outcome.content.contains("could not be converted"));
    }
}

#[test]
fn a_bmp_is_named_but_not_attached_when_it_cannot_be_converted() {
    let files = MemoryFileSystem::new().with_bytes("/w/shot.bmp", bmp_stub());

    let outcome = read(files, json!({"path": "shot.bmp"})).expect("read");

    assert!(outcome.images.is_empty());
    assert!(
        outcome.content.contains("Read image file [image/bmp]"),
        "{}",
        outcome.content
    );
    assert!(
        outcome.content.contains("could not be converted"),
        "{}",
        outcome.content
    );
}

#[test]
fn an_oversized_image_is_named_but_not_attached() {
    let mut png = png_1x1();
    png.resize(4 * 1024 * 1024, 0);
    let files = MemoryFileSystem::new().with_bytes("/w/huge.png", png);

    let outcome = read(files, json!({"path": "huge.png"})).expect("read");

    assert!(outcome.images.is_empty());
    assert!(
        outcome.content.contains("image/png") && outcome.content.contains("not attached"),
        "{}",
        outcome.content
    );
}

#[test]
fn a_file_over_the_byte_cap_is_refused_without_loading_it() {
    let files = MemoryFileSystem::new().with_bytes("/w/huge.txt", vec![b'a'; 16 * 1024 * 1024 + 1]);

    let error = read(files, json!({"path": "huge.txt"})).expect_err("too large");

    assert!(
        matches!(&error, ToolError::Failed(message) if message == "huge.txt holds 16777217 bytes, more than the 16777216-byte read limit"),
        "{error:?}"
    );
}

#[test]
fn arguments_are_checked_before_the_call() {
    let tool = ReadTool::new(OutputShape::pi());

    assert!(tool.validate(&json!({"path": "a"})).is_ok());
    assert!(tool.validate(&json!({"path": "a", "offset": 0})).is_err());
    assert!(tool.validate(&json!({"path": ""})).is_err());
    assert!(tool.validate(&json!({})).is_err());
    assert!(tool.call_reads_only(&json!({"path": "a"})));
}

#[test]
fn pi_file_schema_advertises_numeric_ranges_without_changing_read_validation() {
    let shared = ReadTool::new(OutputShape::pi());
    let pi = ReadTool::presented(ReadPresentation::Pi);
    let schema = &pi.spec().input_schema;
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["required"], json!(["path"]));
    assert!(schema.get("additionalProperties").is_none());
    assert_eq!(schema["properties"]["path"]["type"], "string");
    assert_eq!(shared.spec().input_schema["additionalProperties"], false);
    for field in ["offset", "limit"] {
        let count = &schema["properties"][field];
        assert_eq!(count["type"], "number");
        assert!(count.get("minimum").is_none());
        assert!(count["description"].is_string());
        let original = &shared.spec().input_schema["properties"][field];
        assert_eq!(original["type"], "integer");
        assert_eq!(original["minimum"], 1);
        for invalid in [json!(0), json!(-1), json!(1.5)] {
            assert!(pi.validate(&json!({"path": "a", (field): invalid})).is_err());
        }
    }
}

#[test]
fn the_tool_is_named_read_and_takes_a_path_an_offset_and_a_limit() {
    let tool = ReadTool::new(OutputShape::pi());

    assert_eq!(tool.spec().name.as_str(), "read");
    assert_eq!(tool.spec().risk, ToolRisk::ReadOnly);
    let schema = &tool.spec().input_schema;
    assert_eq!(schema["required"], json!(["path"]));
    assert_eq!(schema["properties"]["offset"]["minimum"], json!(1));
    assert_eq!(schema["properties"]["limit"]["type"], json!("integer"));
}

#[test]
fn a_recovery_command_treats_the_path_as_one_file_name() {
    let name = "-a file's $value.txt";
    let files = MemoryFileSystem::new().with_file(format!("/w/{name}"), "x".repeat(PI_MAX_BYTES + 1));
    let outcome = read(files, json!({"path": name})).expect("read");
    assert!(
        outcome
            .content
            .contains(r"sed -n '1p' './-a file'\''s $value.txt' | head -c 51200")
    );
}

#[test]
fn a_selection_preserves_crlf_and_counts_blank_lines() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", "one\r\n\nthree\r\nfour\n");
    let outcome = read(files, json!({"path": "n.txt", "offset": 2, "limit": 2})).expect("read");
    assert_eq!(
        outcome.content,
        "\nthree\r\n\n[2 more lines in file. Use offset=4 to continue.]"
    );
}

#[test]
fn a_dense_file_can_continue_from_the_last_blank_line() {
    let text = "\n".repeat(16 * 1024 * 1024);
    let read = render_text_read(&text, "dense", Some(text.len()), None).expect("last lines");
    assert_eq!(read.content, "\n");
}

#[test]
fn a_program_may_call_the_reader_whatever_its_presentation() {
    for presentation in [ReadPresentation::Shared, ReadPresentation::Pi] {
        let tool = ReadTool::presented(presentation);
        assert!(tool.script_callable());
        assert_eq!(tool.spec().risk, ToolRisk::ReadOnly);
    }
}
