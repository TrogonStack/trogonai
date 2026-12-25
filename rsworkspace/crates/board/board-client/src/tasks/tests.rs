use super::*;
#[test]
fn worker_receives_task_id_and_explicitly_removes_parent_bearer() {
    let task = crate::new_task_id();
    let command = worker_command("worker", &[], &task);
    let env = command
        .as_std()
        .get_envs()
        .collect::<std::collections::BTreeMap<_, _>>();
    assert!(matches!(env.get(std::ffi::OsStr::new("BOARD_TOKEN")), Some(None)));
    assert!(matches!(env.get(std::ffi::OsStr::new("BOARD_TASK")),Some(Some(id)) if *id == std::ffi::OsStr::new(&task)));
}
#[test]
fn plan_dependencies_reference_task_ids() {
    let id = crate::new_task_id();
    let spec = serde_json::to_vec(&serde_json::json!([{"text": "review", "needs": [id]}])).unwrap();
    let tasks = parse_plan(&spec).unwrap();
    assert_eq!(
        serde_json::to_value(&tasks[0].needs[0]).unwrap(),
        serde_json::json!({"taskId": id})
    );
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
