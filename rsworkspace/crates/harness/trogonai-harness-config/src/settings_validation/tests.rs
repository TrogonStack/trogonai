use super::*;
use crate::settings_patch::{
    PermissionMutation, PermissionPatch, PermissionScope, UserSettingsPatch, WorkspaceDirectoryMutation,
};
use serde_json::json;

fn durable(path: &str) -> DurablePath {
    DurablePath::new(path).expect("an absolute path a settings file can hold")
}

fn user_change() -> SettingsMutation {
    SettingsMutation::User(UserSettingsPatch::default())
}

fn workspace_change() -> SettingsMutation {
    directory_change(WorkspaceDirectoryPatch::Add(durable("/one")))
}

fn directory_change(patch: WorkspaceDirectoryPatch) -> SettingsMutation {
    SettingsMutation::WorkspaceDirectory(WorkspaceDirectoryMutation::new(durable("/workspace"), patch))
}

fn check(document: &Value) -> Result<(), CandidateError> {
    validate_candidate(&document.to_string(), &user_change())
}

#[test]
fn bytes_that_are_not_json_are_not_written_over_a_file_that_is() {
    let outcome = validate_candidate("{broken", &user_change());

    assert!(matches!(outcome, Err(CandidateError::NotJson(_))));
}

#[test]
fn a_settings_file_that_is_not_an_object_is_refused() {
    let outcome = validate_candidate("[1,2]", &user_change());

    assert_eq!(outcome, Err(CandidateError::NotAnObject));
}

#[test]
fn every_key_trogonai_reads_has_to_hold_what_the_next_run_will_read_out_of_it() {
    let refused = [
        json!({ "model": 123 }),
        json!({ "model": "trailing\n" }),
        json!({ "permission_mode": "danger" }),
        json!({ "permission_mode": true }),
        json!({ "credential_source": "somewhere_else" }),
        json!({ "max_agent_steps": -1 }),
        json!({ "max_agent_steps": "12" }),
        json!({ "max_subagent_steps": -1 }),
        json!({ "max_subagent_steps": "12" }),
        json!({ "max_turn_tokens": -1 }),
        json!({ "max_turn_tokens": "200000" }),
        json!({ "max_running_subagents": -1 }),
        json!({ "max_running_subagents": "8" }),
        json!({ "max_session_tokens": -1 }),
        json!({ "max_session_tokens": "1500" }),
        json!({ "max_tool_result_bytes": 1023 }),
        json!({ "skill_match_fuzzy": "yes" }),
        json!({ "fast_mode": "yes" }),
        json!({ "auto_upgrade": 1 }),
        json!({ "update_channel": "nightly" }),
        json!({ "effort": 7 }),
        json!({ "additional_directories": "/one" }),
        json!({ "prompt_history": 7 }),
        json!({ "prompt_history": { "enabled": 1 } }),
        json!({ "statusLine": 7 }),
        json!({ "context_limits": { "not_a_limit": 4096 } }),
        json!({ "provider_order": "bedrock" }),
        json!({ "provider_order": ["bedrock", "bedrock"] }),
        json!({ "provider_order": ["not a slug"] }),
        json!({ "provider_strict": "yes" }),
    ];

    for document in refused {
        assert!(check(&document).is_err(), "{document} would not have loaded");
    }
}

#[test]
fn every_key_trogonai_reads_is_accepted_holding_what_trogonai_writes_there() {
    let document = json!({
        "model": "vendor/model",
        "permission_mode": "AUTO",
        "credential_source": "trogonai_login",
        "max_agent_steps": 0,
        "max_turn_tokens": 200000,
        "max_session_tokens": 1500,
        "max_tool_result_bytes": 1024,
        "skill_match_fuzzy": true,
        "context": false,
        "fast_mode": true,
        "auto_upgrade": false,
        "slash_menu_categories": true,
        "startup_scrollback": false,
        "yolo_acknowledged": true,
        "collapse_tool_calls": true,
        "update_channel": "dev",
        "effort": "high",
        "sandbox": "os",
        "additional_directories": ["/one", "/two"],
        "prompt_history": { "enabled": true },
        "statusLine": { "sandbox": true, "context": false, "session": true, "workspace": true },
        "context_limits": { "skill_file_bytes": 4096 },
        "provider_order": ["bedrock", "vertexAnthropic"],
        "provider_strict": true
    });

    assert_eq!(check(&document), Ok(()));
}

#[test]
fn a_key_trogonai_has_never_heard_of_is_none_of_trogonai_business() {
    let document = json!({ "something_a_later_release_writes": { "deeply": [1, 2] } });

    assert_eq!(check(&document), Ok(()));
}

#[test]
fn a_statusline_line_the_next_run_would_refuse_is_refused_here_too() {
    let document = json!({ "statusLine": { "session": 1 } });

    assert_eq!(
        check(&document),
        Err(CandidateError::NotABoolean { key: "statusLine" }),
        "a file trogonai agrees to write is a file trogonai agrees to read"
    );
}

#[test]
fn an_effort_the_file_says_nothing_about_is_left_saying_nothing() {
    let document = json!({ "effort": null });

    assert_eq!(check(&document), Ok(()));
}

#[test]
fn a_key_trogonai_retired_is_saved_back_whatever_it_holds() {
    for value in [json!("os"), json!("vercel"), json!({ "legacy": true })] {
        let document = json!({ "sandbox": value });
        assert_eq!(
            validate_candidate(&document.to_string(), &user_change()),
            Ok(()),
            "a key trogonai no longer reads is the person's to keep"
        );
    }
}

#[test]
fn the_same_directory_saved_twice_is_refused() {
    let document = json!({ "additional_directories": ["/one", "/one"] });

    assert_eq!(check(&document), Err(CandidateError::DirectoryTwice("/one".to_owned())));
}

#[test]
fn a_saved_directory_trogonai_could_not_reach_is_refused() {
    for holding in [json!(["relative"]), json!([7])] {
        let document = json!({ "additional_directories": holding });
        assert!(matches!(check(&document), Err(CandidateError::NotADirectory(_))));
    }
}

#[test]
fn more_directories_than_trogonai_tracks_is_refused() {
    let saved: Vec<String> = (0..=MAX_ADDITIONAL_DIRECTORIES)
        .map(|index| format!("/one-{index}"))
        .collect();
    let document = json!({ "additional_directories": saved });

    assert_eq!(
        check(&document),
        Err(CandidateError::TooManyDirectories {
            holding: MAX_ADDITIONAL_DIRECTORIES + 1
        })
    );
}

#[test]
fn a_change_to_one_workspace_reads_the_section_it_lands_in() {
    let document = json!({
        "workspaces": { "/workspace": { "permission_mode": "always" } }
    });

    assert!(validate_candidate(&document.to_string(), &workspace_change()).is_err());
}

#[test]
fn a_workspace_section_may_still_hold_a_preference_that_has_moved() {
    let document = json!({
        "workspaces": { "/workspace": { "prompt_history": 7, "statusLine": 7 } }
    });

    assert_eq!(
        validate_candidate(&document.to_string(), &workspace_change()),
        Ok(()),
        "nothing reads them there any more, and refusing the file helps nobody"
    );
    assert!(
        check(&json!({ "prompt_history": 7 })).is_err(),
        "at the root they are still read"
    );
}

#[test]
fn a_change_that_only_takes_something_away_does_not_need_the_workspace_to_be_there() {
    let document = json!({ "model": "vendor/model" });

    for patch in [
        WorkspaceDirectoryPatch::Clear,
        WorkspaceDirectoryPatch::Remove(durable("/one")),
    ] {
        assert_eq!(
            validate_candidate(&document.to_string(), &directory_change(patch)),
            Ok(())
        );
    }

    assert_eq!(
        validate_candidate(
            &document.to_string(),
            &directory_change(WorkspaceDirectoryPatch::Add(durable("/one"))),
        ),
        Err(CandidateError::WorkspaceMissing("/workspace".to_owned())),
        "a directory cannot be added to a workspace the file does not describe"
    );
}

#[test]
fn a_workspace_section_that_is_not_a_section_is_refused() {
    let document = json!({ "workspaces": { "/workspace": 7 } });

    assert_eq!(
        validate_candidate(&document.to_string(), &workspace_change()),
        Err(CandidateError::WorkspaceNotAnObject("/workspace".to_owned()))
    );
}

#[test]
fn a_change_to_the_user_file_does_not_go_looking_for_a_workspace() {
    let document = json!({ "workspaces": 7 });

    assert_eq!(check(&document), Ok(()));
}

#[test]
fn a_rule_that_follows_the_person_is_not_about_any_one_workspace() {
    let document = json!({ "model": "vendor/model" });
    let mutation = SettingsMutation::Permission(PermissionMutation {
        scope: PermissionScope::User,
        patch: PermissionPatch::Reset(crate::settings_patch::AllowlistResetScope::All),
    });

    assert_eq!(validate_candidate(&document.to_string(), &mutation), Ok(()));
}

#[test]
fn a_rule_about_one_workspace_needs_that_workspace_to_be_there() {
    let document = json!({ "model": "vendor/model" });
    let mutation = SettingsMutation::Permission(PermissionMutation {
        scope: PermissionScope::Local(durable("/workspace")),
        patch: PermissionPatch::Reset(crate::settings_patch::AllowlistResetScope::All),
    });

    assert_eq!(
        validate_candidate(&document.to_string(), &mutation),
        Err(CandidateError::WorkspaceMissing("/workspace".to_owned()))
    );
}
