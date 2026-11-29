use super::*;

#[test]
fn a_command_this_session_cannot_run_is_refused() {
    assert!(matches!(effect("/login"), Effect::Refused));
    assert!(matches!(effect("/effort high"), Effect::Refused));
    assert!(matches!(effect("/effort"), Effect::Refused));
    assert!(matches!(effect("/permissions yolo"), Effect::Refused));
    assert!(matches!(effect("/permissions code"), Effect::Refused));
    assert!(matches!(effect("not a command"), Effect::Refused));
}

#[test]
fn model_permission_and_session_commands_name_what_they_do() {
    assert!(matches!(effect("/model"), Effect::ShowModel));
    assert!(matches!(effect("/model rust/test1"), Effect::SelectModel(query) if query == "rust/test1"));
    assert!(matches!(effect("/models"), Effect::ShowModels));
    assert!(matches!(effect("/image picture.png"), Effect::Image(path) if path == "picture.png"));
    assert!(matches!(effect("/permissions"), Effect::ShowPermission));
    assert!(matches!(
        effect("/permissions ask"),
        Effect::SetPermission(PermissionMode::Ask)
    ));
    assert!(matches!(
        effect("/permissions auto"),
        Effect::SetPermission(PermissionMode::Auto)
    ));
    assert!(matches!(
        effect("/permissions full-access"),
        Effect::SetPermission(PermissionMode::Yolo)
    ));
    assert_eq!(permission_label(PermissionMode::Auto), "auto");
    assert_eq!(permission_label(PermissionMode::Ask), "ask");
    assert_eq!(permission_label(PermissionMode::Yolo), "full-access");
    assert!(matches!(effect("/resume"), Effect::ResumeLast));
    assert!(matches!(effect("/new"), Effect::NewSession));
    assert!(matches!(effect("/quit"), Effect::Quit));
}
