//! Pins text the lean prompt experiment has to share with the shipped prompt.

use trogonai_harness_agent_definition::TOOLS_AND_VERIFICATION_SECTION;

const BATCH_LINE: &str =
    "- When several tool calls do not depend on each other, make them together in one step instead of one at a time.";

const LEAN_TOOLS_AND_VERIFICATION: &str =
    include_str!("../../../../../experiments/harness-benchmarks/lean-prompt/definitions/tools-and-verification.md");

#[test]
fn the_lean_prompt_profile_keeps_the_line_that_groups_independent_tool_calls() {
    for prompt in [TOOLS_AND_VERIFICATION_SECTION, LEAN_TOOLS_AND_VERIFICATION] {
        assert!(prompt.lines().any(|line| line == BATCH_LINE), "{prompt}");
    }
}
