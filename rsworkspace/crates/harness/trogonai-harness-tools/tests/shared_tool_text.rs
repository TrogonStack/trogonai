#![allow(clippy::expect_used)]
//! The built-in tools whose text is shared are defined by exactly that text: a
//! provider is sent the description and schema bytes `trogonai_harness_tool_text`
//! holds.

use trogonai_harness_contracts::Tool;
use trogonai_harness_tool_text as text;
use trogonai_harness_tools::OpenFileTool;
use trogonai_harness_tools::web_fetch::WebFetchTool;

fn assert_served_as_written(tool: &dyn Tool, description: &str, schema: &str) {
    let spec = tool.spec();
    assert_eq!(spec.description, description, "{}", spec.name.as_str());
    assert_eq!(
        serde_json::to_string(&spec.input_schema).expect("a schema serializes"),
        schema,
        "{} must serialize to exactly the schema its component sends",
        spec.name.as_str()
    );
}

#[test]
fn the_built_in_tools_with_shared_text_are_written_once() {
    assert_served_as_written(
        &WebFetchTool::new(),
        text::WEB_FETCH_DESCRIPTION,
        text::WEB_FETCH_SCHEMA,
    );
    assert_served_as_written(
        &OpenFileTool::new(),
        text::OPEN_FILE_DESCRIPTION,
        text::OPEN_FILE_SCHEMA,
    );
}
