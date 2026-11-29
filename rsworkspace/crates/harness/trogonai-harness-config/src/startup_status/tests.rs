use super::*;
use crate::settings_parse::SettingsReader;

fn profile() -> StartupStatusReader {
    StartupStatusReader::new(SettingsLayer::Profile)
}

fn model(name: &str) -> Option<SettingsModel> {
    Some(SettingsModel::new(name).expect("a plain model name is one a file can hold"))
}

#[test]
fn a_file_that_states_no_startup_settings_states_nothing() {
    let settings = profile()
        .read_json(r#"{"fast_mode": true}"#)
        .expect("a file may state settings a status line does not report");

    assert_eq!(settings, StartupStatusSettings::new());
}

#[test]
fn startup_effort_matches_the_full_reader_for_names_and_automatic_values() {
    for raw in ["null", "\"auto\"", "\"default\"", "\"xHigh\"", "\"low\""] {
        let text = format!("{{\"effort\":{raw}}}");
        let short = profile().read_json(&text).unwrap();
        let full = SettingsReader::new(SettingsLayer::Profile).read_json(&text).unwrap();
        assert_eq!(short.effort, full.effort);
        assert!(short.effort.is_some());
        assert_eq!(StartupStatusSettings::from_settings(&full), short);
    }
    assert_eq!(profile().read_json("{}").unwrap().effort, None);
}

#[test]
fn malformed_startup_effort_is_refused_the_way_the_full_reader_refuses_it() {
    for raw in ["3", "true", "[]", "{}", "\"bad effort\"", "\"\\u001b\""] {
        let text = format!("{{\"effort\":{raw}}}");
        let short = profile().read_json(&text).unwrap_err();
        let full = SettingsReader::new(SettingsLayer::Profile)
            .read_json(&text)
            .unwrap_err();
        assert_eq!(short, full);
    }
}

#[test]
fn project_effort_is_ignored_even_when_it_is_malformed() {
    let settings = StartupStatusReader::new(SettingsLayer::Project)
        .read_json(r#"{"effort":3}"#)
        .unwrap();
    assert_eq!(settings.effort, None);
}

#[test]
fn workspace_effort_overrides_profile_and_null_clears_a_named_effort() {
    for (raw, expected) in [("\"low\"", "low"), ("null", "auto")] {
        let value: Value = serde_json::from_str(raw).unwrap();
        let text = serde_json::json!({
            "effort": "xhigh",
            "workspaces": {"/repo": {"effort": value}},
        })
        .to_string();
        let mut settings = profile().read_json(&text).unwrap();
        settings.merge(profile().read_workspace_overrides_json(&text, "/repo").unwrap());
        settings.merge(StartupStatusSettings::new());
        assert_eq!(settings.effort.unwrap().label(), expected);
    }
}

#[test]
fn a_persons_own_file_states_the_model_a_session_runs_on() {
    let settings = profile()
        .read_json(r#"{"model": "sonnet", "permission_mode": "yolo"}"#)
        .expect("a person's own file may state both");

    assert_eq!(settings.model, model("sonnet"));
    assert_eq!(settings.permission_mode, Some(PermissionMode::Yolo));
}

#[test]
fn a_committed_file_states_nothing_about_the_person_reading_it() {
    let reader = StartupStatusReader::new(SettingsLayer::Project);

    let settings = reader
        .read_json(r#"{"model": "sonnet", "permission_mode": "yolo", "max_agent_steps": 4}"#)
        .expect("a committed file is read for what it may state");

    assert_eq!(settings.model, None);
    assert_eq!(settings.permission_mode, None);
    assert_eq!(settings.max_agent_steps, MaxAgentSteps::from_count(4).into());
}

#[test]
fn a_model_the_full_load_refuses_is_not_one_a_status_line_claims() {
    let padded = r#"{"model": " sonnet "}"#;

    assert_eq!(profile().read_json(padded), Err(SettingsParseError::Model));
    assert_eq!(
        SettingsReader::new(SettingsLayer::Profile).read_json(padded),
        Err(SettingsParseError::Model)
    );
}

#[test]
fn a_model_left_blank_is_refused_the_way_the_full_load_refuses_it() {
    assert_eq!(profile().read_json(r#"{"model": ""}"#), Err(SettingsParseError::Model));
}

#[test]
fn a_run_that_may_take_no_steps_at_all_may_take_as_many_as_it_needs() {
    let settings = profile()
        .read_json(r#"{"max_agent_steps": 0}"#)
        .expect("no cap is a cap a file may state");

    assert_eq!(settings.max_agent_steps, Some(MaxAgentSteps::Unbounded));
}

#[test]
fn a_count_of_steps_no_run_can_take_is_refused() {
    assert!(profile().read_json(r#"{"max_agent_steps": -1}"#).is_err());
}

#[test]
fn a_value_of_the_wrong_kind_is_refused_by_the_key_that_holds_it() {
    assert_eq!(
        profile().read_json(r#"{"max_agent_steps": "many"}"#),
        Err(SettingsParseError::WrongType {
            key: "max_agent_steps",
            expected: "not a whole number",
        })
    );
}

#[test]
fn a_document_that_is_not_a_document_of_settings_is_refused() {
    assert_eq!(profile().read_json("[]"), Err(SettingsParseError::NotAnObject));
    assert_eq!(profile().read_json("{"), Err(SettingsParseError::NotJson));
}

#[test]
fn a_workspace_entry_states_what_that_workspace_states() {
    let text = r#"{
            "model": "sonnet",
            "workspaces": {
                "/repo": {"model": "opus", "max_agent_steps": 4},
                "/other": {"model": "haiku"}
            }
        }"#;

    let settings = profile()
        .read_workspace_overrides_json(text, "/repo")
        .expect("a workspace entry states settings");

    assert_eq!(settings.model, model("opus"));
    assert_eq!(settings.max_agent_steps, MaxAgentSteps::from_count(4).into());
}

#[test]
fn a_file_read_for_one_workspace_states_nothing_of_its_own() {
    let text = r#"{"model": "sonnet", "workspaces": {"/other": {"model": "haiku"}}}"#;

    let settings = profile()
        .read_workspace_overrides_json(text, "/repo")
        .expect("a workspace nobody wrote an entry for states nothing");

    assert_eq!(settings, StartupStatusSettings::new());
}

#[test]
fn a_file_holding_no_workspace_at_all_states_nothing_for_one() {
    let settings = profile()
        .read_workspace_overrides_json(r#"{"model": "sonnet"}"#, "/repo")
        .expect("a file may have no workspace entries");

    assert_eq!(settings, StartupStatusSettings::new());
}

#[test]
fn the_last_file_to_state_a_startup_setting_is_the_one_that_decided_it() {
    let mut settings = profile()
        .read_json(r#"{"model": "sonnet", "max_agent_steps": 4}"#)
        .expect("a file states settings");
    let stronger = profile()
        .read_json(r#"{"model": "opus"}"#)
        .expect("a stronger file states settings");

    settings.merge(stronger);

    assert_eq!(settings.model, model("opus"));
    assert_eq!(settings.max_agent_steps, MaxAgentSteps::from_count(4).into());
}

#[test]
fn the_few_are_the_same_few_the_long_read_arrived_at() {
    let merged = SettingsReader::new(SettingsLayer::Profile)
        .read_json(r#"{"model": "opus", "max_agent_steps": 4, "fast_mode": true}"#)
        .expect("a file states settings");

    let status = StartupStatusSettings::from_settings(&merged);

    assert_eq!(status.model, model("opus"));
    assert_eq!(status.max_agent_steps, MaxAgentSteps::from_count(4).into());
    assert_eq!(status.permission_mode, None);
}
