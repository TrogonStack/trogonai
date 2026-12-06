//! Public compaction-quality fixtures and measurement.

use trogonai_harness_types::chat::{Message, ToolStatus};
use trogonai_harness_types::{ToolCallId, ToolName};

/// One case in the compaction-quality corpus.
#[derive(Debug, Clone)]
pub struct CompactionQualityCase {
    /// Short, stable name for the case, used in reports.
    pub name: &'static str,
    /// What the case is checking, for a human reading a report.
    pub description: &'static str,
    /// Messages this compaction chunk actually summarized.
    pub source: Vec<Message>,
    /// Messages retained after the context cut; empty when the fixture does not exercise
    /// grounding.
    pub retained: Vec<Message>,
    /// The free-text summary a provider call returned, unmarked, exactly as
    /// the pre-diagnostics compactor would have rendered it verbatim.
    pub raw_summary: String,
}

/// The public compaction-quality corpus.
#[must_use]
pub fn compaction_quality_corpus() -> Vec<CompactionQualityCase> {
    vec![
        CompactionQualityCase {
            name: "exact_user_rule",
            description: "a rule quoting the user's exact words is left unmarked",
            source: vec![Message::user("Keep the fix small.")],
            retained: Vec::new(),
            raw_summary: "R1: the user said \"Keep the fix small.\"".to_owned(),
        },
        CompactionQualityCase {
            name: "missing_citation",
            description: "a named value with no matching evidence is marked unsupported",
            source: vec![Message::user("Fix the parser.")],
            retained: Vec::new(),
            raw_summary: "F1: edited `handler.rs` to fix the parser".to_owned(),
        },
        CompactionQualityCase {
            name: "failed_tool_result",
            description: "a failed tool call described as a success is marked",
            source: vec![Message::tool_result(
                ToolCallId::new("call-tests").expect("valid id"),
                ToolName::new("run_tests").expect("valid name"),
                "2 tests failed",
                ToolStatus::Error,
            )],
            retained: Vec::new(),
            raw_summary: "S1: run_tests succeeded, all tests passed".to_owned(),
        },
        CompactionQualityCase {
            name: "retained_context",
            description: "a fact grounded only in retained context is not falsely unsupported",
            source: vec![Message::user("Continue the refactor.")],
            retained: vec![Message::tool_result(
                ToolCallId::new("call-edit").expect("valid id"),
                ToolName::new("edit_file").expect("valid name"),
                "wrote crates/core/agent/trogonai_harness_agent/src/parser.rs",
                ToolStatus::Success,
            )],
            raw_summary: "F1: the edit touched `crates/core/agent/trogonai_harness_agent/src/parser.rs`"
                .to_owned(),
        },
        CompactionQualityCase {
            name: "superseded_work",
            description:
                "a later status restates and updates an earlier one without erasing it",
            source: vec![
                Message::assistant(
                    Some(
                        "PREVIOUS_DERIVED_SUMMARY (not original user text; archived at previous-summary-1.txt):\nO1: release notes drafted, not yet shipped."
                            .to_owned(),
                    ),
                    Vec::new(),
                ),
                Message::user("Ship the release notes."),
            ],
            retained: Vec::new(),
            raw_summary: "S1: release notes shipped; replaces O1".to_owned(),
        },
        CompactionQualityCase {
            name: "missing_source",
            description: "a claim attributed to the user with no quote at all is marked",
            source: vec![Message::user("Keep the fix small.")],
            retained: Vec::new(),
            raw_summary: "R1: the user wants a small fix".to_owned(),
        },
    ]
}

#[cfg(test)]
mod tests;
