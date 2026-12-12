use super::*;

fn spec(permission_category: Option<PermissionName>) -> ToolSpec {
    ToolSpec {
        name: ToolName::new("write_file").unwrap(),
        description: "Write a file.".to_owned(),
        input_schema: serde_json::from_str(r#"{"type":"object"}"#).unwrap(),
        risk: ToolRisk::Reversible,
        permission_target: PermissionTarget::PathCreateParent,
        permission_category,
    }
}

fn named_spec(name: &str, permission_category: Option<PermissionName>) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).unwrap(),
        ..spec(permission_category)
    }
}

const UNDECLARED: &str = r#"{"name":"write_file","description":"Write a file.","input_schema":{"type":"object"},"risk":"reversible","permission_target":"path_create_parent"}"#;

#[test]
fn a_spec_that_declares_no_category_serializes_as_before() {
    assert_eq!(serde_json::to_string(&spec(None)).unwrap(), UNDECLARED);
}

#[test]
fn a_spec_written_before_the_category_existed_reads_back_without_one() {
    let read: ToolSpec = serde_json::from_str(UNDECLARED).unwrap();
    assert_eq!(read, spec(None));
}

#[test]
fn a_declared_category_round_trips() {
    let declared = spec(Some(PermissionName::new("edit")));
    let written = serde_json::to_string(&declared).unwrap();
    assert_eq!(
        written,
        r#"{"name":"write_file","description":"Write a file.","input_schema":{"type":"object"},"risk":"reversible","permission_target":"path_create_parent","permission_category":"edit"}"#
    );
    let read: ToolSpec = serde_json::from_str(&written).unwrap();
    assert_eq!(read, declared);
}

#[test]
fn a_declared_category_wins_over_the_name() {
    let write = named_spec("write", Some(PermissionName::new("edit")));
    assert_eq!(PermissionName::for_tool(&write).as_str(), "edit");
    assert_eq!(write.subject_name().as_str(), "write");

    let renamed = named_spec("read_file", Some(PermissionName::new("edit")));
    assert_eq!(PermissionName::for_tool(&renamed).as_str(), "edit");
}

#[test]
fn a_spec_that_declares_nothing_is_filed_exactly_as_its_name() {
    for tool in ["write_file", "edit_file", "write", "read_file", "web_fetch"] {
        assert_eq!(
            PermissionName::for_tool(&named_spec(tool, None)),
            PermissionName::for_tool(&ToolName::new(tool).unwrap()),
            "{tool}"
        );
    }
}
