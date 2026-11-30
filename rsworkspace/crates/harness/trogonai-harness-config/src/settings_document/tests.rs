use super::*;
use crate::settings_patch::{
    DurablePath, LanguageServerTrustAction, LanguageServerTrustMutation, SettingsModel, StatuslineItemPatch,
};
use serde_json::json;
use trogonai_harness_contracts::{PermissionAction, PermissionMode};
use trogonai_harness_permissions::{GlobPattern, PermissionRule};
use trogonai_harness_types::{Channel, CredentialSource, EffortName, ReasoningEffort};
use trogonai_harness_workspace::WorkspaceRoot;

fn path(raw: &str) -> DurablePath {
    DurablePath::new(raw).expect("a path a settings file can hold")
}

#[test]
fn approving_declining_and_forgetting_a_language_server_keep_one_answer_per_name() {
    let apply = |root: &mut Value, action| {
        apply_language_server_trust(
            root,
            &LanguageServerTrustMutation::new(path("/work/repo"), action).unwrap(),
        )
        .unwrap()
    };
    let mut root = json!({});

    let approved = apply(
        &mut root,
        LanguageServerTrustAction::Approve {
            name: "rust".to_owned(),
            fingerprint: "ab12".to_owned(),
        },
    );
    assert!(approved.changed && !approved.authority_reduced);
    assert_eq!(
        root,
        json!({"workspaces": {"/work/repo": {"approved_language_servers": {"rust": "ab12"}}}})
    );

    let declined = apply(
        &mut root,
        LanguageServerTrustAction::Reject {
            name: "rust".to_owned(),
        },
    );
    assert!(declined.authority_reduced, "a running server loses its approval");
    assert_eq!(
        root,
        json!({"workspaces": {"/work/repo": {"rejected_language_servers": ["rust"]}}})
    );

    apply(
        &mut root,
        LanguageServerTrustAction::Forget {
            name: "rust".to_owned(),
        },
    );
    assert_eq!(root, json!({}), "nothing left to say about the workspace");
}

fn user(patch: PermissionPatch) -> PermissionMutation {
    PermissionMutation {
        scope: PermissionScope::User,
        patch,
    }
}

fn local(root: &str, patch: PermissionPatch) -> PermissionMutation {
    PermissionMutation {
        scope: PermissionScope::Local(path(root)),
        patch,
    }
}

fn remove(category: &str, pattern: &str) -> PermissionPatch {
    PermissionPatch::Remove {
        category: GlobPattern::new(category),
        pattern: GlobPattern::new(pattern),
    }
}

fn add(category: &str, pattern: &str, action: PermissionAction) -> PermissionPatch {
    PermissionPatch::Add(PermissionRule::new(category, pattern, action))
}

#[test]
fn a_rule_a_person_indented_by_hand_is_still_the_rule_they_wrote() {
    let mut document = json!({
        "permission": { " bash ": { " git status * ": "allow", "keep *": "deny" } }
    });

    let application = apply_permission_mutation(&mut document, &user(remove("bash", "git status *")))
        .expect("a well-formed document");

    assert_eq!(application.permission_rules_removed, 1);
    assert!(application.changed);
    assert_eq!(document, json!({ "permission": { " bash ": { "keep *": "deny" } } }));
}

#[test]
fn a_reset_withdraws_what_was_granted_and_leaves_what_was_refused() {
    let mut document = json!({
        "permission": { " bash ": { " git status * ": "allow", "keep *": "deny" } }
    });

    let application = apply_permission_mutation(
        &mut document,
        &user(PermissionPatch::Reset(AllowlistResetScope::Commands)),
    )
    .expect("a well-formed document");

    assert_eq!(application.permission_rules_removed, 1);
    assert_eq!(
        document,
        json!({ "permission": { " bash ": { "keep *": "deny" } } }),
        "a reset takes back what was allowed and never what was denied"
    );
}

#[test]
fn a_reset_that_finds_nothing_it_covers_leaves_the_file_untouched() {
    let mut document = json!({ "permission": { " bash ": { "keep *": "deny" } } });
    let before = document.clone();

    let application = apply_permission_mutation(
        &mut document,
        &user(PermissionPatch::Reset(AllowlistResetScope::Commands)),
    )
    .expect("a well-formed document");

    assert!(!application.changed);
    assert_eq!(application.permission_rules_removed, 0);
    assert_eq!(document, before);
}

#[test]
fn a_reset_clears_every_rule_the_category_holds_and_the_category_with_them() {
    let mut document = json!({
        "permission": { " bash ": { " one * ": "allow", "two *": "allow" } }
    });

    let application = apply_permission_mutation(
        &mut document,
        &user(PermissionPatch::Reset(AllowlistResetScope::Commands)),
    )
    .expect("a well-formed document");

    assert_eq!(application.permission_rules_removed, 2);
    assert_eq!(document, json!({}), "an emptied file keeps no empty shells");
}

#[test]
fn a_change_to_one_workspace_leaves_the_rules_that_follow_the_person_alone() {
    let mut document = json!({
        "permission": { "bash": { "user *": "allow" } },
        "workspaces": {
            "/tmp/project": {
                "permission": {
                    "bash": { "local *": "allow", "deny *": "deny" },
                    "read": { "*": "allow" }
                }
            }
        }
    });

    let removal = apply_permission_mutation(&mut document, &local("/tmp/project", remove("bash", "local *")))
        .expect("a well-formed document");
    assert_eq!(removal.permission_rules_removed, 1);

    let reset = apply_permission_mutation(
        &mut document,
        &local("/tmp/project", PermissionPatch::Reset(AllowlistResetScope::All)),
    )
    .expect("a well-formed document");
    assert_eq!(reset.permission_rules_removed, 1);

    assert_eq!(
        document,
        json!({
            "permission": { "bash": { "user *": "allow" } },
            "workspaces": {
                "/tmp/project": { "permission": { "bash": { "deny *": "deny" } } }
            }
        })
    );
}

#[test]
fn a_workspace_left_configuring_nothing_is_not_written_back() {
    let mut document = json!({
        "workspaces": { "/tmp/project": { "permission": { "read": { "*": "allow" } } } }
    });

    let application = apply_permission_mutation(
        &mut document,
        &local("/tmp/project", PermissionPatch::Reset(AllowlistResetScope::All)),
    )
    .expect("a well-formed document");

    assert_eq!(application.permission_rules_removed, 1);
    assert_eq!(
        document,
        json!({}),
        "an empty section is retained here and pruned after a workspace patch"
    );
}

#[test]
fn a_rule_the_file_already_holds_is_not_written_over_itself() {
    let mut document = json!({ "permission": { "bash": { "git status": "allow" } } });
    let before = document.clone();

    let application =
        apply_permission_mutation(&mut document, &user(add("bash", "git status", PermissionAction::Allow)))
            .expect("a well-formed document");

    assert!(!application.changed);
    assert_eq!(document, before);
}

#[test]
fn a_rule_that_changes_its_mind_replaces_the_action_and_nothing_else() {
    let mut document = json!({
        "permission": { "bash": { "git status": "allow", "rm *": "deny" } }
    });

    let application =
        apply_permission_mutation(&mut document, &user(add("bash", "git status", PermissionAction::Deny)))
            .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(
        document,
        json!({ "permission": { "bash": { "git status": "deny", "rm *": "deny" } } })
    );
}

#[test]
fn a_category_written_as_one_bare_action_keeps_it_as_the_rule_for_everything() {
    let mut document = json!({ "permission": { "bash": "allow" } });

    let application = apply_permission_mutation(&mut document, &user(add("bash", "rm *", PermissionAction::Deny)))
        .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(
        document,
        json!({ "permission": { "bash": { "*": "allow", "rm *": "deny" } } }),
        "the bare action covered everything, so it becomes the rule that covers everything"
    );
}

#[test]
fn a_first_rule_builds_the_places_it_has_to_live_in() {
    let mut document = json!({ "model": "gpt-5" });

    apply_permission_mutation(
        &mut document,
        &local("/tmp/project", add("read", "*", PermissionAction::Allow)),
    )
    .expect("a well-formed document");

    assert_eq!(
        document,
        json!({
            "model": "gpt-5",
            "workspaces": { "/tmp/project": { "permission": { "read": { "*": "allow" } } } }
        })
    );
}

#[test]
fn a_removal_that_finds_no_such_rule_builds_nothing_to_hold_it() {
    let mut document = json!({ "model": "gpt-5" });

    let application = apply_permission_mutation(&mut document, &local("/tmp/project", remove("bash", "*")))
        .expect("a well-formed document");

    assert!(!application.changed);
    assert_eq!(document, json!({ "model": "gpt-5" }));
}

#[test]
fn each_reset_scope_covers_the_categories_it_names_and_no_others() {
    let categories = ["bash", "url", "open_url", "browser_navigate", "web_fetch", "read", "*"];
    let covered = |scope| {
        categories
            .into_iter()
            .filter(|category| scope_matches_category(scope, category))
            .collect::<Vec<_>>()
    };

    assert_eq!(covered(AllowlistResetScope::Commands), ["bash"]);
    assert_eq!(
        covered(AllowlistResetScope::Urls),
        ["url", "open_url", "browser_navigate"]
    );
    assert_eq!(covered(AllowlistResetScope::WebFetchDomains), ["web_fetch"]);
    assert_eq!(
        covered(AllowlistResetScope::Tools),
        ["read"],
        "the wildcard is not a tool, so clearing tool rules never clears everything"
    );
    assert_eq!(covered(AllowlistResetScope::All), categories);
}

#[test]
fn something_other_than_an_object_where_settings_go_is_refused_not_replaced() {
    let mut document = json!({ "workspaces": "everything" });
    assert_eq!(
        apply_permission_mutation(&mut document, &local("/tmp/project", remove("bash", "*"))),
        Err(DocumentError::NotAnObject("workspaces"))
    );

    let mut document = json!({ "permission": ["bash"] });
    assert_eq!(
        apply_permission_mutation(&mut document, &user(remove("bash", "*"))),
        Err(DocumentError::NotAnObject("permission"))
    );
}

#[test]
fn every_preference_that_moved_has_its_own_file_to_go_back_to() {
    let mut names: Vec<&str> = UserPreferenceField::ALL
        .into_iter()
        .map(UserPreferenceField::snapshot_name)
        .collect();
    names.sort_unstable();
    let count = names.len();
    names.dedup();
    assert_eq!(names.len(), count, "one snapshot per field, never shared");
}

#[test]
fn a_field_that_moved_is_told_apart_from_every_field_that_did_not() {
    let mut moved = MigrationFields::default();
    assert!(moved.is_empty());

    moved.insert(UserPreferenceField::UpdateChannel);
    assert!(moved.contains(UserPreferenceField::UpdateChannel));
    assert!(!moved.is_empty());
    assert!(
        UserPreferenceField::ALL
            .into_iter()
            .filter(|field| moved.contains(*field))
            .count()
            == 1
    );
}

fn model(raw: &str) -> SettingsModel {
    SettingsModel::new(raw).expect("a model name a settings file can hold")
}

fn effort(raw: &str) -> ReasoningEffort {
    ReasoningEffort::Named(EffortName::new(raw).expect("an effort a provider named"))
}

fn statusline(item: StatuslineItem, enabled: bool) -> Option<StatuslineItemPatch> {
    Some(StatuslineItemPatch { item, enabled })
}

#[test]
fn every_preference_a_person_set_lands_where_the_next_run_looks_for_it() {
    let mut document = json!({ "future": { "nested": 7 } });

    let application = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            model_preference: Some(ModelPreferencePatch {
                provider: ProviderId::Gateway,
                model: model("openai/gpt-5.4"),
            }),
            permission_mode: Some(PermissionMode::Yolo),
            yolo_acknowledged: Some(true),
            effort: Some(effort("high")),
            fast_mode: Some(true),
            slash_menu_categories: Some(false),
            collapse_tool_calls: Some(true),
            update_channel: Some(Channel::Dev),
            startup_scrollback: Some(false),
            prompt_history_enabled: Some(false),
            statusline_item: statusline(StatuslineItem::Session, true),
            notification_turn_end: Some(true),
            notification_attention_required: Some(false),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(application.legacy_fields_removed, 0);
    assert_eq!(
        serde_json::to_string(&document).expect("a document that serializes"),
        concat!(
            r#"{"future":{"nested":7},"models":{"gateway":"openai/gpt-5.4"},"#,
            r#""permission_mode":"full-access","yolo_acknowledged":true,"effort":"high","#,
            r#""fast_mode":true,"fast_mode_model_bound":true,"slash_menu_categories":false,"#,
            r#""collapse_tool_calls":true,"update_channel":"dev","#,
            r#""startup_scrollback":false,"prompt_history":{"enabled":false},"#,
            r#""status_line":{"session":true},"#,
            r#""sound":{"turn_end":true,"attention_required":false}}"#,
        ),
        "a preference a person set is written beside what the file already said"
    );
}

#[test]
fn a_notification_a_person_changed_leaves_the_others_saying_what_they_said() {
    let mut document = json!({
        "notifications": { "attention_required": true, "future": 7 },
        "workspaces": {
            "/workspace": {
                "notifications": { "turn_end": false, "attention_required": false, "future": 8 }
            }
        }
    });

    let application = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            notification_turn_end: Some(true),
            notification_max: Some(true),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(application.legacy_fields_removed, 0);
    assert_eq!(
        document,
        json!({
            "notifications": {
                "attention_required": true, "future": 7
            },
            "sound": {"turn_end": true, "max": true},
            "workspaces": {
                "/workspace": {
                    "notifications": {
                        "turn_end": false, "attention_required": false, "future": 8
                    }
                }
            }
        }),
        "notifications are not a preference a workspace copy is retired for"
    );
}

#[test]
fn a_preference_set_once_is_retired_from_every_workspace_that_copied_it() {
    let mut document = json!({
        "model": "old/global",
        "future": 7,
        "workspaces": {
            "/workspace/a": {
                "model": "workspace/a",
                "permission_mode": "ask",
                "collapse_tool_calls": true,
                "sandbox": "none"
            },
            "/workspace/b": {
                "model": "workspace/b",
                "permission_mode": "auto",
                "collapse_tool_calls": true,
                "effort": "low"
            },
            "legacy-string": "preserve-me"
        }
    });

    let application = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            model_preference: Some(ModelPreferencePatch {
                provider: ProviderId::Gateway,
                model: model("openai/gpt-5.4"),
            }),
            permission_mode: Some(PermissionMode::Auto),
            collapse_tool_calls: Some(true),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert_eq!(application.legacy_fields_removed, 6);
    assert_eq!(application.legacy_workspaces_changed, 2);
    assert_eq!(
        document,
        json!({
            "models": { "gateway": "openai/gpt-5.4" },
            "future": 7,
            "permission_mode": "auto",
            "collapse_tool_calls": true,
            "workspaces": {
                "/workspace/a": { "sandbox": "none" },
                "/workspace/b": { "effort": "low" },
                "legacy-string": "preserve-me"
            }
        }),
        "what a workspace configures that is not a person's preference stays"
    );
}

#[test]
fn a_workspace_copy_of_a_preference_nobody_set_is_left_where_it_is() {
    let mut document = json!({
        "workspaces": {
            "/workspace/current": { "output_level": "quiet" },
            "/workspace/unrelated": { "model": 123, "future": true }
        }
    });

    let application = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            startup_scrollback: Some(false),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(application.legacy_fields_removed, 0);
    assert_eq!(
        document,
        json!({
            "startup_scrollback": false,
            "workspaces": {
                "/workspace/current": { "output_level": "quiet" },
                "/workspace/unrelated": { "model": 123, "future": true }
            }
        }),
        "a run that set one preference does not decide what the rest say"
    );
}

#[test]
fn a_container_that_only_held_a_retired_value_goes_with_it() {
    let mut document = json!({
        "prompt_history": { "future": 1 },
        "statusLine": { "context": true, "future": 2 },
        "workspaces": {
            "/workspace/a": {
                "prompt_history": { "enabled": true, "future": 3 },
                "statusLine": { "session": false, "context": false, "future": 4 }
            },
            "/workspace/b": { "prompt_history": "preserve", "statusLine": 7 },
            "/workspace/c": { "prompt_history": { "enabled": false } }
        }
    });

    let application = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            prompt_history_enabled: Some(false),
            statusline_item: statusline(StatuslineItem::Session, true),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert_eq!(application.legacy_fields_removed, 3);
    assert_eq!(application.legacy_workspaces_changed, 2);
    assert_eq!(
        document,
        json!({
            "prompt_history": { "future": 1, "enabled": false },
            "statusLine": { "context": true, "future": 2 },
            "status_line": { "session": true },
            "workspaces": {
                "/workspace/a": {
                    "prompt_history": { "future": 3 },
                    "statusLine": { "context": false, "future": 4 }
                },
                "/workspace/b": { "prompt_history": "preserve", "statusLine": 7 }
            }
        }),
        "a container holding something other than settings is not read as one"
    );
}

#[test]
fn the_last_copy_retired_takes_the_empty_section_header_with_it() {
    let mut document = json!({
        "startup_scrollback": true,
        "workspaces": { "/workspace": { "startup_scrollback": false } }
    });

    let application = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            startup_scrollback: Some(false),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert_eq!(application.legacy_fields_removed, 1);
    assert_eq!(application.legacy_workspaces_changed, 1);
    assert_eq!(
        document,
        json!({ "startup_scrollback": false }),
        "a heading over nothing is not left in a file people read"
    );
}

#[test]
fn clearing_the_credential_choice_removes_the_key_rather_than_blanking_it() {
    let mut document = json!({ "model": "m", "credential_source": "trogonai_login" });

    let application = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            credential_source: CredentialSourcePatch::Clear,
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(document, json!({ "model": "m" }));

    let again = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            credential_source: CredentialSourcePatch::Clear,
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert!(!again.changed, "clearing a choice nobody made is not a change to save");
}

#[test]
fn naming_the_credential_trogonai_signs_in_with_writes_it_down() {
    let mut document = json!({});

    let application = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            credential_source: CredentialSourcePatch::Set(CredentialSource::StoredKey),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(document, json!({ "credential_source": "stored_key" }));
}

#[test]
fn a_provider_patch_writes_one_bounded_provider_model_collection() {
    let mut document = json!({ "model": "gateway/model" });

    let application = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            provider: Some(ProviderId::Codex),
            model_preference: Some(ModelPreferencePatch {
                provider: ProviderId::Codex,
                model: model("gpt-5.4-mini"),
            }),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(document["model"], "gateway/model");
    assert_eq!(document["provider"], "codex");
    assert_eq!(document["models"]["codex"], "gpt-5.4-mini");
    assert!(document.get("codex_model").is_none());
    assert_eq!(ProviderId::parse("codex"), Some(ProviderId::Codex));
}

#[test]
fn a_model_and_fast_patch_binds_the_fast_preference_atomically() {
    let mut document = json!({
        "models": { "gateway": "provider/old" },
        "fast_mode": true
    });

    apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            model_preference: Some(ModelPreferencePatch {
                provider: ProviderId::Gateway,
                model: model("provider/fast-toggle"),
            }),
            fast_mode: Some(true),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");
    assert_eq!(document["fast_mode_model_bound"], true);

    apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            model_preference: Some(ModelPreferencePatch {
                provider: ProviderId::Gateway,
                model: model("provider/default"),
            }),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");
    assert!(document.get("fast_mode_model_bound").is_none());
}

#[test]
fn a_string_array_that_already_matches_is_not_rewritten() {
    let mut object = Map::new();
    object.insert("servers".to_owned(), json!(["alpha", "beta"]));
    assert!(!put_string_array(&mut object, "servers", &["alpha", "beta"]));
    assert!(put_string_array(&mut object, "servers", &["alpha", "gamma"]));
}

#[test]
fn a_preference_that_already_says_what_was_asked_is_not_rewritten() {
    let mut document = json!({
        "startup_scrollback": false,
        "prompt_history": { "enabled": true },
        "status_line": { "context": false }
    });

    let application = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            startup_scrollback: Some(false),
            prompt_history_enabled: Some(true),
            statusline_item: statusline(StatuslineItem::Context, false),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert!(
        !application.changed,
        "a file's timestamp does not move for a change that changes nothing"
    );
}

#[test]
fn something_other_than_an_object_where_a_preference_nests_is_refused() {
    let cases = [
        (json!({ "prompt_history": 7 }), "prompt_history"),
        (json!({ "statusLine": 7 }), "statusLine"),
        (json!({ "notifications": 7 }), "notifications"),
        (json!({ "workspaces": 7 }), "workspaces"),
    ];

    for (document, key) in cases {
        let mut document = document;
        let before = document.clone();
        let outcome = apply_user_patch(
            &mut document,
            &UserSettingsPatch {
                prompt_history_enabled: Some(true),
                statusline_item: statusline(StatuslineItem::Session, true),
                notification_max: Some(true),
                model_preference: Some(ModelPreferencePatch {
                    provider: ProviderId::Gateway,
                    model: model("openai/gpt-5.4"),
                }),
                ..UserSettingsPatch::default()
            },
        );

        assert_eq!(outcome, Err(DocumentError::NotAnObject(key)));
        assert_ne!(
            document, before,
            "the refusal is what stops the write, not an untouched document"
        );
    }
}

#[test]
fn which_preferences_moved_is_reported_beside_how_many() {
    let mut document = json!({
        "workspaces": {
            "/workspace": {
                "model": "workspace/model",
                "update_channel": "dev",
                "statusLine": { "session": true }
            }
        }
    });

    let application = apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            model_preference: Some(ModelPreferencePatch {
                provider: ProviderId::Gateway,
                model: model("openai/gpt-5.4"),
            }),
            update_channel: Some(Channel::Stable),
            statusline_item: statusline(StatuslineItem::Session, false),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert_eq!(application.legacy_fields_removed, 3);
    for field in [
        UserPreferenceField::Model,
        UserPreferenceField::UpdateChannel,
        UserPreferenceField::StatuslineSession,
    ] {
        assert!(
            application.migration_fields.contains(field),
            "a value trogonai is about to lose is named so it can be saved first"
        );
    }
    assert!(
        !application.migration_fields.contains(UserPreferenceField::Effort),
        "a preference nobody set is not reported as one that moved"
    );
}

fn saved(source: &str, identity: &str) -> SavedSource {
    SavedSource::new(
        source,
        WorkspaceRoot::new(identity).expect("an absolute directory"),
        true,
    )
}

fn directories(root: &str, patch: WorkspaceDirectoryPatch) -> WorkspaceDirectoryMutation {
    WorkspaceDirectoryMutation::new(path(root), patch)
}

fn seeing(mutation: WorkspaceDirectoryMutation, observed: Vec<SavedSource>) -> WorkspaceDirectoryMutation {
    mutation
        .with_observed_sources(observed)
        .expect("sources a settings file can hold")
}

fn saved_list(document: &Value, root: &str) -> Vec<String> {
    document["workspaces"][root]["additional_directories"]
        .as_array()
        .expect("a list of saved directories")
        .iter()
        .map(|entry| entry.as_str().expect("a saved directory is text").to_owned())
        .collect()
}

#[test]
fn a_directory_the_caller_never_saw_is_left_where_another_trogonai_put_it() {
    let mut document = json!({
        "workspaces": {
            "/workspace": { "additional_directories": ["/observed-alias", "/unseen"] }
        }
    });

    let application = apply_workspace_directory_mutation(
        &mut document,
        &seeing(
            directories("/workspace", WorkspaceDirectoryPatch::Remove(path("/first"))),
            vec![saved("/observed-alias", "/first")],
        ),
    )
    .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(
        saved_list(&document, "/workspace"),
        ["/unseen"],
        "a spelling this run never resolved may be one another run just added"
    );
}

#[test]
fn a_survivor_is_written_back_under_what_it_resolves_to_now() {
    let mut document = json!({
        "workspaces": {
            "/workspace": {
                "additional_directories": ["/removed-link", "/survivor-link"]
            }
        }
    });

    let application = apply_workspace_directory_mutation(
        &mut document,
        &seeing(
            directories("/workspace", WorkspaceDirectoryPatch::Remove(path("/removed"))),
            vec![saved("/removed-link", "/removed"), saved("/survivor-link", "/survivor")],
        ),
    )
    .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(
        saved_list(&document, "/workspace"),
        ["/survivor"],
        "a spelling that has been retargeted since is settled while trogonai is here"
    );
}

#[test]
fn every_spelling_of_the_directory_being_withdrawn_goes_with_it() {
    let mut document = json!({
        "workspaces": {
            "/workspace": {
                "additional_directories": [
                    "/unseen-before",
                    "/target-alias",
                    "/survivor-alias-a",
                    "/survivor",
                    "/survivor-alias-b",
                    "/unseen-after"
                ]
            }
        }
    });

    apply_workspace_directory_mutation(
        &mut document,
        &seeing(
            directories("/workspace", WorkspaceDirectoryPatch::Remove(path("/target"))),
            vec![
                saved("/target-alias", "/target"),
                saved("/survivor-alias-a", "/survivor"),
                saved("/survivor-alias-b", "/survivor"),
            ],
        ),
    )
    .expect("a well-formed document");

    assert_eq!(
        saved_list(&document, "/workspace"),
        ["/unseen-before", "/survivor", "/unseen-after"],
        "two spellings of one directory are one directory, kept once"
    );
}

#[test]
fn a_directory_saved_under_its_own_name_is_withdrawn_by_that_name() {
    let mut document = json!({
        "workspaces": {
            "/workspace": {
                "additional_directories": ["/unseen-before", "/target", "/unseen-after"]
            }
        }
    });

    apply_workspace_directory_mutation(
        &mut document,
        &seeing(
            directories("/workspace", WorkspaceDirectoryPatch::Remove(path("/target"))),
            vec![saved("/target-alias", "/target")],
        ),
    )
    .expect("a well-formed document");

    assert_eq!(saved_list(&document, "/workspace"), ["/unseen-before", "/unseen-after"]);
}

#[test]
fn withdrawing_a_directory_this_run_never_resolved_changes_nothing() {
    let mut document = json!({
        "workspaces": { "/workspace": { "additional_directories": ["/saved"] } }
    });
    let before = document.clone();

    let application = apply_workspace_directory_mutation(
        &mut document,
        &seeing(
            directories("/workspace", WorkspaceDirectoryPatch::Remove(path("/target"))),
            vec![saved("/saved", "/saved")],
        ),
    )
    .expect("a well-formed document");

    assert!(!application.changed);
    assert_eq!(
        document, before,
        "trogonai-agent does not withdraw a directory on the strength of a name it never matched"
    );
}

#[test]
fn an_alias_of_a_directory_already_saved_is_not_saved_twice() {
    let mut document = json!({
        "workspaces": {
            "/workspace": { "additional_directories": ["/survivor-alias", "/survivor"] }
        }
    });

    apply_workspace_directory_mutation(
        &mut document,
        &seeing(
            directories("/workspace", WorkspaceDirectoryPatch::Add(path("/added"))),
            vec![saved("/survivor-alias", "/survivor")],
        ),
    )
    .expect("a well-formed document");

    assert_eq!(
        saved_list(&document, "/workspace"),
        ["/survivor", "/added"],
        "the spelling the caller could not account for is the one that is kept"
    );
}

#[test]
fn a_directory_a_workspace_already_reaches_only_has_its_spelling_settled() {
    let mut document = json!({
        "workspaces": { "/workspace": { "additional_directories": ["/saved-link"] } }
    });

    let application = apply_workspace_directory_mutation(
        &mut document,
        &seeing(
            directories("/workspace", WorkspaceDirectoryPatch::Add(path("/first"))),
            vec![saved("/saved-link", "/first")],
        ),
    )
    .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(
        saved_list(&document, "/workspace"),
        ["/first"],
        "adding what is already reachable settles the spelling and adds nothing"
    );
}

#[test]
fn aliases_of_one_directory_are_compacted_before_the_capacity_is_counted() {
    let aliases: Vec<String> = (0..MAX_ADDITIONAL_DIRECTORIES)
        .map(|index| format!("/shared-link-{index}"))
        .collect();
    let mut document = json!({
        "workspaces": { "/workspace": { "additional_directories": aliases } }
    });
    let observed = (0..MAX_ADDITIONAL_DIRECTORIES)
        .map(|index| saved(&format!("/shared-link-{index}"), "/shared"))
        .collect();

    apply_workspace_directory_mutation(
        &mut document,
        &seeing(
            directories("/workspace", WorkspaceDirectoryPatch::Add(path("/added"))),
            observed,
        ),
    )
    .expect("a well-formed document");

    assert_eq!(
        saved_list(&document, "/workspace"),
        ["/shared", "/added"],
        "a list of sixteen spellings of one directory is a list of one directory"
    );
}

#[test]
fn a_directory_the_command_line_named_and_the_file_holds_is_counted_once() {
    let saved_paths: Vec<String> = (0..MAX_ADDITIONAL_DIRECTORIES - 1)
        .map(|index| format!("/unseen-{index}"))
        .collect();
    let mut document = json!({
        "workspaces": { "/workspace": { "additional_directories": saved_paths } }
    });

    apply_workspace_directory_mutation(
        &mut document,
        &directories("/workspace", WorkspaceDirectoryPatch::Add(path("/added")))
            .with_command_line_directories(vec![path("/unseen-0")])
            .expect("directories a settings file can hold"),
    )
    .expect("a well-formed document");

    let list = saved_list(&document, "/workspace");
    assert_eq!(list.len(), MAX_ADDITIONAL_DIRECTORIES);
    assert_eq!(list[MAX_ADDITIONAL_DIRECTORIES - 1], "/added");
}

#[test]
fn one_directory_more_than_trogonai_tracks_is_refused_rather_than_dropped() {
    let saved_paths: Vec<String> = (0..MAX_ADDITIONAL_DIRECTORIES)
        .map(|index| format!("/unseen-{index}"))
        .collect();
    let mut document = json!({
        "workspaces": { "/workspace": { "additional_directories": saved_paths } }
    });
    let before = document.clone();

    let outcome = apply_workspace_directory_mutation(
        &mut document,
        &directories("/workspace", WorkspaceDirectoryPatch::Add(path("/added"))),
    );

    assert_eq!(outcome, Err(DocumentError::TooManyDirectories));
    assert_eq!(
        document, before,
        "a refused change does not quietly cost the person a directory"
    );
}

#[test]
fn a_workspace_that_reaches_nothing_else_is_not_written_back() {
    let mut document = json!({
        "workspaces": { "/workspace": { "additional_directories": ["/shared"] } }
    });

    let application = apply_workspace_directory_mutation(
        &mut document,
        &directories("/workspace", WorkspaceDirectoryPatch::Clear),
    )
    .expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(document, json!({}));
}

#[test]
fn something_other_than_a_list_of_paths_where_directories_go_is_refused() {
    for holding in [json!(7), json!(["/saved", 7])] {
        let mut document = json!({ "workspaces": { "/workspace": {} } });
        document["workspaces"]["/workspace"]["additional_directories"] = holding;

        let outcome = apply_workspace_directory_mutation(
            &mut document,
            &directories("/workspace", WorkspaceDirectoryPatch::Add(path("/added"))),
        );

        assert_eq!(outcome, Err(DocumentError::NotADirectoryList));
    }
}

#[test]
fn a_saved_document_holds_its_keys_in_the_order_the_file_had_them() {
    let mut document = json!({ "model": "vendor/model" });
    apply_user_patch(
        &mut document,
        &UserSettingsPatch {
            fast_mode: Some(true),
            ..UserSettingsPatch::default()
        },
    )
    .expect("a well-formed document");

    assert_eq!(
        render_document(&document),
        "{\"model\":\"vendor/model\",\"fast_mode\":true}\n"
    );
}

#[test]
fn a_saved_document_says_what_the_contract_would_have_said() {
    let document = json!({
        "whole": 1.0,
        "fractional": 1.5,
        "counted": 12,
        "negative": -3,
        "nothing": null,
        "list": [true, false, "a\"b"],
        "nested": { "deep": { "deeper": [] } }
    });

    assert_eq!(
        render_document(&document),
        concat!(
            "{\"whole\":1,\"fractional\":1.5,\"counted\":12,\"negative\":-3,",
            "\"nothing\":null,\"list\":[true,false,\"a\\\"b\"],",
            "\"nested\":{\"deep\":{\"deeper\":[]}}}\n"
        )
    );
}

#[test]
fn a_key_with_something_awkward_in_it_survives_the_round_trip() {
    let mut document = Map::new();
    document.insert("a\"b\n\u{7}c".to_owned(), Value::Bool(true));
    let document = Value::Object(document);

    let rendered = render_document(&document);
    assert_eq!(
        serde_json::from_str::<Value>(&rendered).expect("what trogonai wrote is JSON"),
        document
    );
}

#[test]
fn a_rule_added_with_a_fix_is_written_with_it() {
    let mut document = json!({});
    let rule = PermissionRule::new("bash", "git push *", PermissionAction::Deny).with_fix("Open a pull request.");

    let application =
        apply_permission_mutation(&mut document, &user(PermissionPatch::Add(rule))).expect("a well-formed document");

    assert!(application.changed);
    assert_eq!(
        document,
        json!({ "permission": { "bash": { "git push *": { "action": "deny", "fix": "Open a pull request." } } } })
    );
}

#[test]
fn adding_a_rule_again_without_a_fix_keeps_the_fix_a_person_wrote() {
    let written =
        json!({ "permission": { "bash": { "git push *": { "action": "deny", "fix": "Open a pull request." } } } });
    let mut document = written.clone();

    let application =
        apply_permission_mutation(&mut document, &user(add("bash", "git push *", PermissionAction::Deny)))
            .expect("a well-formed document");

    assert!(!application.changed);
    assert_eq!(document, written);
}
