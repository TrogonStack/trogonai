#![allow(clippy::expect_used, clippy::unwrap_used)]

//! The MCP parser must retain useful text independently of its model projection.

use serde_json::{Value, json};
use trogonai_harness_mcp::call_result::CallStatus;
use trogonai_harness_mcp::features::tools::Protocol;
use trogonai_harness_tooling::OutputLimit;
use trogonai_harness_tooling::mcp_result::{ExtractOptions, extract};
use trogonai_harness_types::{McpServerId, ToolName};

#[test]
fn a_large_text_item_is_a_successful_capped_result_in_both_protocols() {
    for protocol in [Protocol::Legacy, Protocol::Modern] {
        for is_error in [false, true] {
            let mut result = json!({"content":[{"type":"text","text":format!("{}TAIL", "x".repeat(1536 * 1024))}]});
            result["isError"] = json!(is_error);
            if protocol == Protocol::Modern {
                result["resultType"] = json!("complete");
            }
            let response = json!({"jsonrpc":"2.0","id":1,"result":result}).to_string();
            let extracted = extract(&ExtractOptions {
                server_name: &McpServerId::new("bulk").unwrap(),
                tool_name: &ToolName::new("mcp_bulk_large").unwrap(),
                response: &response,
                limit: OutputLimit { max_bytes: 4096 },
                protocol,
                output_schema_json: None,
                legacy_wire: None,
            });
            assert_eq!(
                extracted.status,
                if is_error {
                    CallStatus::ToolFailure
                } else {
                    CallStatus::Success
                },
                "{}",
                extracted.model_output
            );
            let full = extracted
                .durable_text
                .as_ref()
                .expect("complete text remains available for actual storage");
            assert!(full.as_str().contains("TAIL"));
            assert!(full.as_str().len() > 1536 * 1024);
            let value: Value = serde_json::from_str(&extracted.model_output).unwrap();
            assert_eq!(value["result"]["truncated"], true);
            assert!(extracted.model_output.len() <= 4096);
            assert_eq!(extracted.clone().into_model_output(), extracted.model_output);
        }
    }
}
