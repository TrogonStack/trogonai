#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "The test builds the exact hosted frame shape under test."
    )
)]

use serde_json::json;

use super::*;

#[test]
fn large_exports_do_not_hide_tool_receipts_or_imply_partial_settlement() {
    let large = "x".repeat(jsonrpc::FRAME_RESOURCE_BYTE_LIMIT);
    let mut response = json!({"stopReason":"end_turn","_meta":{"libtrogonai":{"hosted":{
        "history":[large],"responseCheckpoint":{"responseId":"resp_prior"},"toolBatches":[["terminal"]],"receivedMessageIds":[large],"pendingMessageIds":["correction"]
    }}}});
    bound_response(&mut response);
    let meta = &response["_meta"]["libtrogonai"]["hosted"];
    assert!(meta.get("receivedMessageIds").is_none() && meta.get("pendingMessageIds").is_none());
    assert_eq!(meta["historyUnavailable"], "frame_limit");
    assert!(meta.get("responseCheckpoint").is_none());
    assert_eq!(meta["metadataUnavailable"], "frame_limit");
    assert_eq!(meta["toolBatches"], json!([["terminal"]]));
    assert_eq!(response["stopReason"], "end_turn");
}
