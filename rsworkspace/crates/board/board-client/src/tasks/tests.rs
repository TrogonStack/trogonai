use super::*;
#[test]
fn worker_receives_task_id_and_explicitly_removes_parent_bearer() {
    let command = worker_command("worker", &[], "thread");
    let env = command
        .as_std()
        .get_envs()
        .collect::<std::collections::BTreeMap<_, _>>();
    assert!(matches!(env.get(std::ffi::OsStr::new("BOARD_TOKEN")), Some(None)));
    assert!(matches!(env.get(std::ffi::OsStr::new("BOARD_TASK")),Some(Some(id)) if *id=="thread"));
}
#[test]
fn plan_parser_rejects_unknown_fields_including_nested_references() {
    assert!(parse_plan(br#"[{"text":"ship","need":[]}]"#).is_err());
    assert!(parse_plan(br#"[{"text":"ship","needs":[{"key":"work","typo":true}]}]"#).is_err());
    let rows =
        parse_plan(br#"[{"key":"work","text":"write"},{"text":"review","needs":[{"key":"work"}],"for":"reviewer"}]"#)
            .unwrap();
    assert_eq!(rows[1].assignee.as_deref(), Some("reviewer"));
}
