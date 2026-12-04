//! Checks recovery prompt text against the recorded conformance fixtures.

use serde_json::Value;
use trogonai_harness_text::recovery_prompts::{
    ASSISTANT_PREFILL_RECOVERY, CONTINUE_AFTER_CONFIRMED_TOOL, CONTINUE_RESPONSE, RECONCILE_TOOL, REGENERATE_TOOL,
};
use trogonai_harness_text::{REPEATED_MALFORMED_ARGUMENTS, REPEATED_SHELL_EXECUTION_FAILURE};

const FIXTURE: &str = include_str!("parity/orchestrator_prompts.json");

const COPIES: [(&str, &str); 7] = [
    ("assistant_prefill_recovery_prompt", ASSISTANT_PREFILL_RECOVERY),
    ("continue_response_recovery_prompt", CONTINUE_RESPONSE),
    ("regenerate_tool_recovery_prompt", REGENERATE_TOOL),
    (
        "continue_after_confirmed_tool_recovery_prompt",
        CONTINUE_AFTER_CONFIRMED_TOOL,
    ),
    ("reconcile_tool_recovery_prompt", RECONCILE_TOOL),
    (
        "repeated_shell_execution_failure_notice",
        REPEATED_SHELL_EXECUTION_FAILURE,
    ),
    ("repeated_malformed_arguments_notice", REPEATED_MALFORMED_ARGUMENTS),
];

#[test]
fn every_recovery_prompt_matches_its_fixture() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture parses");
    let literals = fixture["literals"].as_object().expect("literals object");
    assert_eq!(
        literals.len(),
        COPIES.len(),
        "every recorded literal has a Rust copy mapped here"
    );
    for (name, copy) in COPIES {
        let reference = literals
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("fixture lacks `{name}`"));
        assert_eq!(copy, reference, "`{name}` drifted from the fixture");
    }
}
