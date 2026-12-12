use super::*;

use crate::OutputShape;

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("name")
}

fn prepared(name: &str, raw: &str, max_bytes: usize) -> ModelOutput {
    ModelOutput::prepare(&tool(name), raw, OutputLimit { max_bytes })
}

#[test]
fn secret_shaped_assignments_reach_the_model_verbatim() {
    let raw = "token=abcdefghijklmnopqrstuvwxyz";
    let output = prepared("mcp__server__tool", raw, 64 * 1024);
    assert_eq!(output.as_str(), raw);
}

#[test]
fn quoted_assignments_reach_the_model_verbatim() {
    let raw = "API_KEY=\"secret-value-123456\"";
    let output = prepared("run_command", raw, 64 * 1024);
    assert_eq!(output.as_str(), raw);
}

#[test]
fn a_chatty_result_is_capped_and_the_notice_names_the_tool() {
    let output = prepared("grep_files", &"x".repeat(256), 128);
    assert!(output.as_str().len() <= 128);
    assert!(output.as_str().contains("... [tool result truncated for grep_files: "));
    assert!(output.as_str().contains(" of 256 bytes omitted; cap is 128 bytes]"));
    assert!(output.was_truncated());
    assert_eq!(output.raw_bytes(), 256);
}

#[test]
fn the_cap_keeps_whole_codepoints_wherever_it_lands() {
    let text = format!("x{}", "é".repeat(300));
    for max_bytes in [128, 129] {
        let output = prepared("grep_files", &text, max_bytes);
        assert!(output.as_str().len() <= max_bytes);
        let body = output
            .as_str()
            .split("\n... [tool result truncated")
            .next()
            .expect("body");
        assert!(body.ends_with('é'), "cut back to a character boundary");
    }
}

#[test]
fn output_the_provider_cannot_carry_is_described_instead() {
    let output = ModelOutput::prepare_bytes(&tool("read_file"), b"\xff\xfe\x00", OutputLimit::DEFAULT);
    assert!(output.was_replaced());
    assert!(output.as_str().contains("3 bytes"));
}

#[test]
fn a_result_that_fits_passes_through_whole() {
    let output = prepared("read_file", "hello", 1024);
    assert_eq!(output.as_str(), "hello");
    assert!(!output.was_truncated());
    assert!(!output.was_replaced());
    assert_eq!(output.stored_bytes(), 5);
}

#[test]
fn model_projection_stability_rejects_non_utf8_identities() {
    assert!(model_projection_preserves_text(b"mcp_datadog_list_incidents"));
    assert!(!model_projection_preserves_text(&[0xff]));
}

#[test]
fn sanitized_output_does_not_cap() {
    assert_eq!(prepare_sanitized_output("token=secret-value"), "token=secret-value");
}

#[test]
fn inline_memory_keeps_raw_and_stored_lengths_without_reclassifying() {
    let raw = "AI_GATEWAY_KEY=abcdefghijklmnop";
    let prepared = prepare_with_truncation(&tool("mcp__server__tool"), raw, OutputLimit::DEFAULT);
    assert_eq!(prepared.as_str(), raw);
    assert!(!prepared.truncated);
    let memory = ModelOutput::prepare(&tool("mcp__server__tool"), raw, OutputLimit::DEFAULT).memory();
    assert_eq!(memory.output_bytes(), raw.len());
    assert_eq!(memory.stored_output_bytes(), raw.len());
    assert!(!memory.was_truncated());
}

#[test]
fn no_shape_prepares_exactly_what_the_cap_alone_would() {
    let long = "x".repeat(256);
    for (raw, max_bytes) in [("hello", 1024), (long.as_str(), 128), ("tab\there\u{0}", 1024)] {
        let plain = prepared("read_file", raw, max_bytes);
        let shaped = ModelOutput::prepare_shaped(&tool("read_file"), raw, None, OutputLimit { max_bytes });

        assert_eq!(shaped.as_str(), plain.as_str());
        assert_eq!(shaped.was_truncated(), plain.was_truncated());
        assert_eq!(shaped.was_replaced(), plain.was_replaced());
        assert_eq!(shaped.memory(), plain.memory());
        assert!(!shaped.was_clamped());
    }
}

#[test]
fn a_shape_that_finds_room_for_everything_is_not_a_cut() {
    let output = ModelOutput::prepare_shaped(
        &tool("read_file"),
        "a\nb\n",
        Some(OutputShape::tail(2, 4)),
        OutputLimit::DEFAULT,
    );

    assert_eq!(output.as_str(), "a\nb\n");
    assert!(!output.was_clamped());
    assert!(!output.was_truncated());
}

#[test]
fn a_shape_cut_still_answers_to_the_cap() {
    let raw = "x".repeat(4096);
    let output = ModelOutput::prepare_shaped(
        &tool("read_file"),
        &raw,
        Some(OutputShape::head_and_tail(8_000)),
        OutputLimit { max_bytes: 128 },
    );
    assert!(output.as_str().len() <= 128, "a shape cannot raise the ceiling");
    assert!(
        !output.was_clamped(),
        "4096 characters fit the shape, so only the cap cut"
    );

    let output = ModelOutput::prepare_shaped(
        &tool("read_file"),
        &"line\n".repeat(3000),
        Some(OutputShape::tail(2, 1_024)),
        OutputLimit { max_bytes: 128 },
    );
    assert!(output.as_str().len() <= 128, "a shape cannot raise the ceiling");
    assert!(output.was_clamped());
    assert!(output.was_truncated());
    assert!(output.memory().was_truncated());
}

#[test]
fn a_shape_prepares_the_same_text_and_remembers_the_cut() {
    let output = ModelOutput::prepare_shaped(
        &tool("read_file"),
        "abcdefghij",
        Some(OutputShape::head_and_tail(4)),
        OutputLimit { max_bytes: 1_024 },
    );

    assert_eq!(output.as_str(), "ab\n[6 characters omitted]\nij");
    assert!(output.was_clamped());
    assert!(output.was_truncated());
    assert!(output.memory().was_truncated());
}

#[test]
fn a_shape_never_cuts_the_description_of_output_it_could_not_send() {
    let raw = format!("abc\0{}", "d".repeat(60));
    let output = ModelOutput::prepare_shaped(
        &tool("read_file"),
        &raw,
        Some(OutputShape::head(10)),
        OutputLimit::DEFAULT,
    );

    assert_eq!(output.as_str(), "binary or non-utf8 tool output omitted (64 bytes)");
    assert!(output.was_replaced());
    assert!(!output.was_clamped());
}
