use super::*;
use crate::embedding::PromptImage;

#[test]
fn prompt_blocks_keep_the_wire_key_order() {
    let images = [PromptImage {
        bytes: vec![1, 2, 3],
        media_type: "image/png".to_owned(),
    }];
    let encoded = serde_json::to_string(&prompt_blocks("hello", &images)).expect("blocks serialize");

    assert_eq!(
        r#"[{"type":"text","text":"hello"},{"type":"image","data":"AQID","mimeType":"image/png"}]"#,
        encoded
    );
}
