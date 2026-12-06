use super::*;

#[test]
fn a_report_matches_what_the_native_reporter_sent() {
    assert_eq!(
        Request::Report {
            state: State::Working,
            status: Some("editing"),
        }
        .line(7, "w1:p1"),
        "{\"id\":\"7\",\"method\":\"pane.report_agent\",\"params\":{\"pane_id\":\"w1:p1\",\
             \"source\":\"custom:trogonai\",\"agent\":\"trogonai\",\"state\":\"working\",\
             \"custom_status\":\"editing\"}}"
    );
    assert_eq!(
        Request::Report {
            state: State::Idle,
            status: None,
        }
        .line(1, "w1:p1"),
        "{\"id\":\"1\",\"method\":\"pane.report_agent\",\"params\":{\"pane_id\":\"w1:p1\",\
             \"source\":\"custom:trogonai\",\"agent\":\"trogonai\",\"state\":\"idle\"}}"
    );
}

#[test]
fn a_pane_id_is_escaped_rather_than_breaking_the_line() {
    let line = Request::Report {
        state: State::Blocked,
        status: None,
    }
    .line(2, "pane\"x\n");
    assert!(line.contains("\"pane_id\":\"pane\\\"x\\n\""), "{line}");
    assert!(!line.contains('\n'));
}

#[test]
fn announce_and_release_name_and_clear_the_pane() {
    assert_eq!(
        announce().map(|request| request.line(4, "w1:p1")),
        [
            "{\"id\":\"4\",\"method\":\"pane.rename\",\"params\":{\"pane_id\":\"w1:p1\",\"label\":\"trogonai\"}}",
            "{\"id\":\"4\",\"method\":\"agent.rename\",\"params\":{\"target\":\"w1:p1\",\"name\":\"trogonai\"}}",
        ]
    );
    assert_eq!(
        release().map(|request| request.line(6, "w1:p1")),
        [
            "{\"id\":\"6\",\"method\":\"agent.rename\",\"params\":{\"target\":\"w1:p1\",\"name\":null}}",
            "{\"id\":\"6\",\"method\":\"pane.clear_agent_authority\",\"params\":{\"pane_id\":\"w1:p1\",\"source\":\"custom:trogonai\"}}",
            "{\"id\":\"6\",\"method\":\"pane.rename\",\"params\":{\"pane_id\":\"w1:p1\",\"label\":null}}",
        ]
    );
}

#[test]
fn a_session_report_carries_the_command_that_reopens_it() {
    assert_eq!(
        Request::Session("r-sessionX").line(3, "w1:p1"),
        "{\"id\":\"3\",\"method\":\"pane.report_agent_session\",\"params\":{\"pane_id\":\"w1:p1\",\
             \"source\":\"custom:trogonai\",\"agent\":\"trogonai\",\"agent_session_id\":\"r-sessionX\",\
             \"resume_argv\":[\"trogonai\",\"--resume\",\"r-sessionX\"]}}"
    );
}
