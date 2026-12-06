use super::*;
use crate::modes::ToolPolicy;

#[test]
fn shipped_modes_represent_cli_permissions_in_acp_order() {
    let modes = builtin_modes();
    let expected = [
        (
            "auto",
            "Auto",
            "Check actions with an automatic safety review instead of asking",
            PermissionMode::Auto,
        ),
        (
            "ask",
            "Ask",
            "Request permission before making any changes",
            PermissionMode::Ask,
        ),
        (
            "full-access",
            "Full access",
            "Run every action without asking, outside the sandbox",
            PermissionMode::Yolo,
        ),
    ];
    assert_eq!(modes.len(), expected.len());
    for (mode, (id, name, description, permission)) in modes.iter().zip(expected) {
        assert_eq!(mode.id().as_str(), id);
        assert_eq!(mode.name(), name);
        assert_eq!(mode.description(), description);
        assert_eq!(mode.permission_mode(), permission);
        assert_eq!(mode.tool_policy(), ToolPolicy::Full);
    }
}

#[test]
fn the_default_matches_the_automatic_startup_policy() {
    let modes = builtin_mode_set(ReadOnlyTools::none());
    assert_eq!(DEFAULT_MODE_ID, "auto");
    assert_eq!(modes.default_mode(), Some(&default_mode_id()));
    assert_eq!(
        modes
            .lookup(&default_mode_id())
            .expect("the default is registered")
            .permission_mode(),
        PermissionMode::Auto
    );
}

#[test]
fn removed_and_unregistered_names_match_nothing() {
    let modes = builtin_mode_set(ReadOnlyTools::none());
    for id in ["code", "yolo", "unknown"] {
        assert!(modes.lookup(&ModeId::new(id).expect("ordinary identifier")).is_none());
    }
}
