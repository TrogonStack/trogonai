//! A server's words shown in the MCP menu cannot paint over the terminal,
//! while the copy inserted into the composer stays the server's own.

use trogonai_harness_mcp::menu_preview::{MAX_MENU_PREVIEW_BYTES, MenuPreview, PreviewSource};

#[test]
fn mcp_menu_preview_display_flattens_untrusted_multi_line_content() {
    let raw = "line one\n\nline two\x1b]0;owned\x07";
    let preview = MenuPreview::new(PreviewSource::Resource, raw);

    assert_eq!(
        preview.display(),
        "MCP resource · untrusted content\n\nline one line two\\x1b]0;owned\\x07"
    );
    assert!(!preview.display().contains("\\x0a"));
    assert_eq!(preview.insert(), raw);
}

#[test]
fn a_tool_schema_preview_reads_its_json_on_one_line() {
    let schema = "{\n  \"type\": \"object\"\n}";
    let preview = MenuPreview::of_tool_schema(schema);

    assert_eq!(
        preview.display(),
        "MCP tool schema · untrusted metadata\n\n{ \"type\": \"object\" }"
    );
    assert_eq!(preview.insert(), schema);
}

#[test]
fn a_preview_keeps_at_most_its_byte_budget_of_the_servers_content() {
    let raw = "é".repeat(MAX_MENU_PREVIEW_BYTES);
    let preview = MenuPreview::new(PreviewSource::Prompt, &raw);

    assert!(preview.insert().len() <= MAX_MENU_PREVIEW_BYTES);
    assert!(raw.starts_with(preview.insert()));
    assert!(preview.display().len() <= PreviewSource::Prompt.heading().len() + MAX_MENU_PREVIEW_BYTES);
}
