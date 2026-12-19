use super::*;
use crate::{EditPresentation, EditTool};
use trogonai_harness_contracts::Tool;

#[test]
fn wording_only_changes_existing_descriptions() {
    let tool = EditTool::presented(EditPresentation::Pi);
    let mut expected = tool.spec().clone();
    expected.description = "Batch edit".into();
    expected.input_schema["properties"]["edits"]["items"]["properties"]["oldText"]["description"] = "Match".into();
    let wording = ToolWording {
        description: Some("Batch edit"),
        parameters: &[
            ("/properties/edits/items/properties/oldText", "Match"),
            ("/properties/edits/items", "absent"),
            ("/required", "change"),
            ("/properties/path/type", "number"),
            ("/unknown", "new"),
        ],
    };
    assert_eq!(tool.with_wording(&wording).spec(), &expected);
}
