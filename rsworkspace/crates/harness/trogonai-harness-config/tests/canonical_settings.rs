//! Canonical settings names preserve legacy read and wire compatibility.

use serde_json::json;
use trogonai_harness_config::{
    SettingsLayer, SettingsReader, StatuslineItem, StatuslineItemPatch, UserSettingsPatch, apply_user_patch,
};
use trogonai_harness_contracts::PermissionMode;

#[test]
fn canonical_setting_children_override_legacy_children_and_keep_fallbacks() {
    let settings = SettingsReader::new(SettingsLayer::Profile)
        .read(&json!({
            "notifications":{"turn_end":false,"attention_required":true,"max":true},
            "sound":{"turn_end":true},
            "statusLine":{"context":false,"session":true,"workspace":false},
            "status_line":{"context":true,"workspace":true}
        }))
        .unwrap();
    assert_eq!(settings.notification_turn_end, Some(true));
    assert_eq!(settings.notification_attention_required, Some(true));
    assert_eq!(settings.notification_max, Some(true));
    assert_eq!(settings.statusline_context, Some(true));
    assert_eq!(settings.statusline_session, Some(true));
    assert_eq!(settings.statusline_workspace, Some(true));
}

#[test]
fn setting_writers_use_canonical_names_and_preserve_unrelated_legacy_siblings() {
    let mut root =
        json!({"notifications":{"turn_end":true,"future":7,"max":true},"statusLine":{"context":false,"future":9}});
    apply_user_patch(
        &mut root,
        &UserSettingsPatch {
            notification_turn_end: Some(false),
            statusline_item: Some(StatuslineItemPatch {
                item: StatuslineItem::Context,
                enabled: true,
            }),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(root["sound"]["turn_end"], false);
    assert_eq!(root["status_line"]["context"], true);
    assert!(root["notifications"]["turn_end"].is_null());
    assert!(root["statusLine"]["context"].is_null());
    assert_eq!(root["notifications"]["future"], 7);
    assert_eq!(root["notifications"]["max"], true);
    assert_eq!(root["statusLine"]["future"], 9);
}

#[test]
fn new_permission_settings_use_full_access_while_legacy_read_and_wire_tag_remain() {
    let mut root = json!({});
    apply_user_patch(
        &mut root,
        &UserSettingsPatch {
            permission_mode: Some(PermissionMode::Yolo),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(root["permission_mode"], "full-access");
    assert_eq!(
        SettingsReader::new(SettingsLayer::Profile)
            .read(&json!({"permission_mode":"yolo"}))
            .unwrap()
            .permission_mode,
        Some(PermissionMode::Yolo)
    );
    assert_eq!(serde_json::to_value(PermissionMode::Yolo).unwrap(), "yolo");
    assert_eq!(PermissionMode::Yolo.label(), "yolo");
}

#[test]
fn setting_the_same_legacy_value_migrates_only_that_child_once() {
    let mut root = json!({"statusLine":{"context":false,"future":7}});
    let patch = UserSettingsPatch {
        statusline_item: Some(StatuslineItemPatch {
            item: StatuslineItem::Context,
            enabled: false,
        }),
        ..Default::default()
    };
    assert!(apply_user_patch(&mut root, &patch).unwrap().changed);
    assert_eq!(root, json!({"statusLine":{"future":7},"status_line":{"context":false}}));
    assert!(!apply_user_patch(&mut root, &patch).unwrap().changed);
}
