use super::*;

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
