use super::*;

fn name() -> ConnectionResourceName {
    ConnectionResourceName::new("project-a", "connection-a").unwrap()
}

#[test]
fn round_trips_through_proto() {
    let proto = name().to_proto();
    assert_eq!(ConnectionResourceName::try_from(&proto).unwrap(), name());
    assert!(name().matches(&proto));
}

#[test]
fn displays_as_resource_path() {
    assert_eq!(name().to_string(), "projects/project-a/connections/connection-a");
}

#[test]
fn another_project_is_another_connection() {
    let other = ConnectionResourceName::new("project-b", "connection-a").unwrap();
    assert!(!other.matches(&name().to_proto()));
}

#[test]
fn rejects_missing_parts() {
    let mut proto = name().to_proto();
    proto.resource_parent = MessageField::none();
    assert_eq!(
        ConnectionResourceName::try_from(&proto),
        Err(ConnectionResourceNameError::Missing("resource_parent.project_id"))
    );
    let mut proto = name().to_proto();
    proto.connection_id = MessageField::none();
    assert_eq!(
        ConnectionResourceName::try_from(&proto),
        Err(ConnectionResourceNameError::Missing("connection_id"))
    );
}

#[test]
fn rejects_empty_segments() {
    assert_eq!(
        ConnectionResourceName::new("", "connection-a"),
        Err(TextFieldError::Empty { field: "project_id" })
    );
    assert_eq!(
        ConnectionResourceName::new("project-a", ""),
        Err(TextFieldError::Empty { field: "connection_id" })
    );
}
