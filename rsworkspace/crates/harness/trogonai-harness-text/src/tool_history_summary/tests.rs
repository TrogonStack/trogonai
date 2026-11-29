use super::*;

#[test]
fn an_empty_result_gets_the_short_terminal_summary() {
    assert_eq!(
        legacy_terminal_tool_summary("exec", None),
        "[Prior terminal exec action completed.]"
    );
}

#[test]
fn terminal_summary_includes_a_bounded_prefix_of_the_stored_result() {
    let body = "x".repeat(5000);
    let summary = legacy_terminal_tool_summary("write", Some(&body));
    assert!(summary.starts_with("[Prior terminal write action completed. Stored result follows.]\n"));
    assert_eq!(
        summary.len(),
        "[Prior terminal write action completed. Stored result follows.]\n".len() + SUMMARY_PREFIX_BYTES
    );
}

#[test]
fn subagent_summary_uses_the_subagent_wording() {
    assert_eq!(
        subagent_history_summary("run", Some("done")),
        "[Prior subagent run action completed. Stored result follows.]\n\
             done"
    );
}
