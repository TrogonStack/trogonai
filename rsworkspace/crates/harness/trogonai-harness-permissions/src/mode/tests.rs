use super::*;

#[test]
fn child_mode_wins_over_live_root_and_captured() {
    assert_eq!(
        permission_mode_for_action(PermissionMode::Ask, Some(PermissionMode::Auto), None),
        PermissionMode::Auto
    );
    assert_eq!(
        permission_mode_for_action(
            PermissionMode::Ask,
            Some(PermissionMode::Auto),
            Some(PermissionMode::Yolo)
        ),
        PermissionMode::Yolo
    );
}

#[test]
fn without_a_child_live_root_wins_over_captured() {
    assert_eq!(
        permission_mode_for_action(PermissionMode::Ask, None, None),
        PermissionMode::Ask
    );
    assert_eq!(
        permission_mode_for_action(PermissionMode::Ask, Some(PermissionMode::Auto), None),
        PermissionMode::Auto
    );
}

#[test]
fn auto_mode_context_matches_the_contract_noninteractive_fixture() {
    assert_eq!(
        permission_mode_context(PermissionMode::Auto),
        "Runtime context: permission mode is auto. After configured rules, session grants, and deterministic safe-tool authority, trogonai sends each unresolved action to a narrow safety reviewer. A clear result authorizes only that exact action. A caution or unavailable result holds only that action and returns advice without opening a permission screen, disabling tools, or ending the turn. Exact cautions are reused for this turn; choose a materially different safe action or explain why no safe path remains. Tool admission and exact live revalidation remain authoritative."
    );
}

#[test]
fn ask_mode_context_names_tool_admission_as_authoritative() {
    let text = permission_mode_context(PermissionMode::Ask);
    assert!(text.starts_with("Runtime context: permission mode is ask."));
    assert!(text.ends_with("Tool admission remains authoritative."));
}

#[test]
fn full_access_mode_context_names_full_access_not_yolo() {
    let text = permission_mode_context(PermissionMode::Yolo);
    assert!(text.contains("permission mode is full access"));
    assert!(!text.contains("yolo"));
}
