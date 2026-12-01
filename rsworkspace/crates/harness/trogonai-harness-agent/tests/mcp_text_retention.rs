//! Result storage failure cannot turn a bounded result into an unreadable handle.

use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_agent::runtime_execution_memory::retain_durable_tool_text;
use trogonai_harness_agent::runtime_execution_memory::{
    ToolOutputConfig, merge_execution_result_memory, prepare_tool_execution_output,
};
use trogonai_harness_agent::tool_contracts::ToolExecutionResult;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};
use trogonai_harness_tooling::OutputLimit;
use trogonai_harness_tools::result_store::{ResultHandle, read_for_replay};
use trogonai_harness_types::{DurableToolText, ToolCall, ToolCallId, ToolName};

#[test]
fn a_failed_full_text_write_keeps_valid_capped_json_and_publishes_no_handle() {
    block_on(async {
        let root = MemoryPrivateDir::new();
        let faults = root.faults().clone();
        let mut capability = SessionChildCapability::init(root, "/session", Mode::Writable)
            .await
            .unwrap();
        let call = ToolCall::local(
            ToolCallId::new("large").unwrap(),
            ToolName::new("mcp_bulk_large").unwrap(),
            "{}".into(),
        );
        let projection = json!({"server":"bulk","tool":"mcp_bulk_large","result":{"truncated":true,"content":[{"type":"text","text":"bounded preview"}]}}).to_string();
        let mut execution = ToolExecutionResult::success(projection.clone());
        execution.durable_text = Some(DurableToolText::new("x".repeat(1536 * 1024)).unwrap());
        faults.fail_rename();
        retain_durable_tool_text(
            Some(&mut capability),
            &call,
            &mut execution,
            OutputLimit { max_bytes: 4096 },
        )
        .await;
        assert_eq!(execution.model_output, projection);
        let value: Value = serde_json::from_str(&execution.model_output).unwrap();
        assert_eq!(value["result"]["truncated"], true);
        assert!(execution.model_output.len() <= 4096);
        assert!(
            execution
                .tool_result_memory
                .as_ref()
                .and_then(|memory| memory.output().handle())
                .is_none()
        );
        assert!(execution.durable_text.is_none());
    });
}

#[test]
fn durable_text_construction_is_bounded_and_debug_does_not_dump_its_contents() {
    let at_limit = DurableToolText::new("x".repeat(DurableToolText::MAX_BYTES)).unwrap();
    assert_eq!(at_limit.as_str().len(), DurableToolText::MAX_BYTES);
    assert!(format!("{at_limit:?}").len() < 100);
    assert!(DurableToolText::new("x".repeat(DurableToolText::MAX_BYTES + 1)).is_err());
}

#[test]
fn transient_full_text_is_not_serialized_into_tool_outcome_records() {
    let mut outcome = trogonai_harness_contracts::ToolOutcome::text("bounded preview");
    outcome.durable_text = Some(DurableToolText::new("not-in-the-record".repeat(1000)).unwrap());
    let encoded = serde_json::to_string(&outcome).unwrap();
    assert!(!encoded.contains("not-in-the-record"));
    let restored: trogonai_harness_contracts::ToolOutcome = serde_json::from_str(&encoded).unwrap();
    assert_eq!(restored.content, "bounded preview");
    assert!(restored.durable_text.is_none());
}

#[test]
fn successful_retention_keeps_small_budgets_and_the_written_handle_through_settlement() {
    block_on(async {
        for max_bytes in [1024, 4096] {
            let root = MemoryPrivateDir::new();
            let mut capability = SessionChildCapability::init(root, "/session", Mode::Writable)
                .await
                .unwrap();
            let call = ToolCall::local(
                ToolCallId::new("large").unwrap(),
                ToolName::new("mcp_bulk_large").unwrap(),
                "{}".into(),
            );
            let full =
                json!({"result":{"content":[{"type":"text","text":format!("{}TAIL", "x".repeat(1536 * 1024))}]}})
                    .to_string();
            let mut execution = ToolExecutionResult::success("{\"truncated\":true}");
            execution.durable_text = Some(DurableToolText::new(full.clone()).unwrap());
            let limit = OutputLimit { max_bytes };
            retain_durable_tool_text(Some(&mut capability), &call, &mut execution, limit).await;
            let settled = prepare_tool_execution_output(
                ToolOutputConfig {
                    store_available: true,
                    limit,
                    required_command_replay: false,
                },
                &call,
                &execution,
                None,
            )
            .unwrap();
            let memory = merge_execution_result_memory(settled.memory().clone(), &execution);
            let written = memory.output().handle().expect("the complete text was retained");
            let advertised = settled
                .model_output()
                .split("<tool_result_handle>")
                .skip(1)
                .map(|part| part.split("</tool_result_handle>").next().unwrap())
                .collect::<Vec<_>>();
            assert!(!advertised.is_empty(), "a stored result must remain accessible");
            for handle in advertised {
                assert_eq!(
                    handle, written,
                    "settlement advertised a different artifact at cap {max_bytes}"
                );
                let handle = ResultHandle::parse(handle).unwrap();
                let restored = read_for_replay(&mut capability, &handle, full.len()).await.unwrap();
                assert_eq!(restored, full);
            }
            assert!(
                execution.model_output.len() <= max_bytes,
                "retention exceeded cap {max_bytes}"
            );
            assert!(
                settled.model_output().len() <= max_bytes,
                "settlement exceeded cap {max_bytes}"
            );
        }
    });
}
