//! Whether restored history references shell handles this process no longer owns.

use crate::constants::SHELL_ID_KEY_ESCAPED;
use crate::constants::SHELL_ID_KEY_RAW;
use crate::constants::SHELL_PREFIX;
use trogonai_harness_tooling::managed_execution::Runtime as ManagedExecutionRuntime;
use trogonai_harness_types::history::HistoryTurn;

/// Collects every shell execution id referenced by restored history turns.
///
/// Slices borrow from the turns, so history must outlive the returned list.
/// Matches both raw and JSON-escaped tool result envelopes.
pub fn collect_referenced_shell_ids(history: &[HistoryTurn]) -> Vec<&str> {
    let mut ids = Vec::new();
    for turn in history {
        match turn {
            HistoryTurn::Assistant(entry) => {
                if let Some(replay) = &entry.provider_replay {
                    collect_shell_ids_from_text(&replay.parts_json, &mut ids);
                }
                collect_shell_ids_from_execution(&entry.execution, &mut ids);
            }
            HistoryTurn::Interrupted(entry) => {
                if let Some(call) = &entry.tool_call {
                    collect_shell_ids_from_text(&call.arguments_json, &mut ids);
                    if let Some(result) = call.provider_result() {
                        collect_shell_ids_from_text(result, &mut ids);
                    }
                }
                collect_shell_ids_from_execution(&entry.execution, &mut ids);
            }
            HistoryTurn::CompactedSummary(_) => {}
        }
    }
    ids
}

/// True when restored history references shell execution handles that `exec`
/// does not own.
pub fn detect_stale_shell_handles(history: &[HistoryTurn], exec: &ManagedExecutionRuntime) -> bool {
    collect_referenced_shell_ids(history)
        .into_iter()
        .any(|id| exec.state_for(id).is_none())
}

/// Records whether restored history references shell handles this process does not own.
pub fn update_stale_shell_handles(
    session: &mut crate::runtime::SessionRuntime,
    history: &[HistoryTurn],
    exec: &ManagedExecutionRuntime,
) {
    session.set_has_stale_shell_handles(detect_stale_shell_handles(history, exec));
}

fn collect_shell_ids_from_execution<'a>(
    execution: &'a trogonai_harness_types::ExecutionMemory,
    out: &mut Vec<&'a str>,
) {
    for step in &execution.tool_steps {
        for call in &step.tool_calls {
            collect_shell_ids_from_text(&call.arguments_json, out);
            if let Some(result) = call.provider_result() {
                collect_shell_ids_from_text(result, out);
            }
        }
        for result in &step.tool_results {
            collect_shell_ids_from_text(&result.output, out);
            if let Some(preview) = result.memory.output().preview() {
                collect_shell_ids_from_text(preview, out);
            }
        }
        if let Some(replay) = &step.provider_replay {
            collect_shell_ids_from_text(&replay.parts_json, out);
        }
    }
}

fn collect_shell_ids_from_text<'a>(text: &'a str, out: &mut Vec<&'a str>) {
    collect_shell_ids_with_key(text, SHELL_ID_KEY_RAW, out);
    collect_shell_ids_with_key(text, SHELL_ID_KEY_ESCAPED, out);
}

fn collect_shell_ids_with_key<'a>(text: &'a str, key: &str, out: &mut Vec<&'a str>) {
    let mut from = 0;
    while let Some(rel) = text[from..].find(key) {
        let at = from + rel;
        from = at + key.len();
        let id_start = at + key.len() - SHELL_PREFIX.len();
        let mut id_end = id_start + SHELL_PREFIX.len();
        while id_end < text.len() {
            let byte = text.as_bytes()[id_end];
            if !byte.is_ascii_alphanumeric() && byte != b'-' && byte != b'_' {
                break;
            }
            id_end += 1;
        }
        if id_end == id_start + SHELL_PREFIX.len() {
            continue;
        }
        let id = &text[id_start..id_end];
        if !out.contains(&id) {
            out.push(id);
        }
    }
}

#[cfg(test)]
#[path = "shell_handle_staleness_tests.rs"]
mod tests;
