//! A named path the operating system refuses is answered in the same words by
//! every tool that opens it: an actionable refusal the model corrects from,
//! never a permission denial it could argue with, and never an empty success.

use serde_json::json;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_tooling::DispatchOutcome;
use trogonai_harness_types::ToolStatus;

use super::support::Fixture;

const SUGGESTION: &str = "permissions cannot override the operating system";

fn locked_file() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/locked.txt", "alpha secret\n")
        .with_refused("/w/locked.txt")
}

fn assert_os_refusal(result: &DispatchOutcome, tool: &str) {
    assert_eq!(result.status, ToolStatus::Error, "{tool}: {}", result.content);
    let body: serde_json::Value =
        serde_json::from_str(&result.content).unwrap_or_else(|_| panic!("{tool}: {}", result.content));
    assert_eq!(body["error"]["details"]["error"], "AccessDenied", "{tool}: {body}");
    assert_eq!(body["error"]["details"]["path"], "locked.txt", "{tool}: {body}");
    assert!(
        result.content.contains(SUGGESTION),
        "{tool}: {}",
        result.content
    );
    assert!(!result.content.contains("secret"), "{tool}: {}", result.content);
    assert!(!result.content.contains("user_denied"), "{tool}: {}", result.content);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn the_tools_that_open_a_named_file_answer_an_os_refusal_as_an_actionable_refusal() {
    assert_os_refusal(
        &Fixture::new(locked_file()).run("read_file", json!({"path": "locked.txt"})),
        "read_file",
    );
    assert_os_refusal(
        &Fixture::new(locked_file()).run("grep_files", json!({"pattern": "alpha", "path": "locked.txt"})),
        "grep_files",
    );
}
