use super::*;

fn methods(event: Event<'_>) -> Vec<String> {
    plan(event)
        .iter()
        .map(|request| {
            let line: serde_json::Value = serde_json::from_str(&request.line(1, "w1:p1")).unwrap();
            let params = &line["params"];
            match line["method"].as_str().unwrap() {
                "pane.report_agent" => format!(
                    "report {}{}",
                    params["state"].as_str().unwrap(),
                    params["custom_status"]
                        .as_str()
                        .map(|status| format!(" {status}"))
                        .unwrap_or_default()
                ),
                "pane.report_agent_session" => {
                    format!("session {}", params["agent_session_id"].as_str().unwrap())
                }
                other => format!(
                    "{other} {}",
                    params
                        .get("label")
                        .or(params.get("name"))
                        .map_or(String::new(), ToString::to_string)
                ),
            }
        })
        .collect()
}

#[test]
fn a_resumable_session_claims_the_pane_before_naming_its_session() {
    assert_eq!(
        methods(Event::SessionStart {
            session: Some("r-sessionX"),
            resumable: true,
        }),
        [
            "report idle",
            "pane.rename \"trogonai\"",
            "agent.rename \"trogonai\"",
            "session r-sessionX",
        ]
    );
}

#[test]
fn a_session_not_yet_on_disk_is_not_offered_for_resume() {
    for (session, resumable) in [(Some("r-sessionX"), false), (None, true), (Some(""), true)] {
        assert_eq!(
            methods(Event::SessionStart { session, resumable }),
            ["report idle", "pane.rename \"trogonai\"", "agent.rename \"trogonai\""],
            "{session:?} {resumable}"
        );
    }
}

#[test]
fn turns_and_waits_report_their_state() {
    assert_eq!(methods(Event::TurnStart), ["report working"]);
    assert_eq!(methods(Event::Attention("permission")), ["report blocked permission"]);
    assert_eq!(methods(Event::TurnEnd), ["report idle"]);
}

#[test]
fn ending_a_session_releases_the_pane() {
    assert_eq!(
        methods(Event::SessionEnd),
        ["agent.rename null", "pane.clear_agent_authority ", "pane.rename null",]
    );
}
