use super::*;

const ASKED: &str = "4f0c";

fn answered(status_code: u16, message: &str) -> Error {
    DockerResponseServerError {
        status_code,
        message: message.to_owned(),
    }
}

#[test]
fn a_404_is_a_missing_container() {
    assert!(is_missing_container(&answered(404, "No such container: 4f0c"), ASKED));
}

#[test]
fn podmans_500_naming_the_container_is_a_missing_container() {
    let error = answered(500, "no container with ID 4f0c found in database: no such container");
    assert!(is_missing_container(&error, ASKED));
}

#[test]
fn podmans_500_from_a_lookup_by_the_asked_name_is_a_missing_container() {
    let error = answered(500, r#"no container with name or ID "4f0c" found: no such container"#);
    assert!(is_missing_container(&error, ASKED));
}

#[test]
fn a_500_about_anything_else_is_not() {
    for message in [
        "no container with ID 9a2b found in database: no such container",
        r#"no container with name or ID "9a2b" found: no such container"#,
        "getting network of container 4f0c: no container with ID 9a2b found in database: no such container",
        "database is locked",
    ] {
        assert!(!is_missing_container(&answered(500, message), ASKED), "{message}");
    }
}

#[test]
fn another_status_is_not() {
    let error = answered(409, "no container with ID 4f0c found in database: no such container");
    assert!(!is_missing_container(&error, ASKED));
}
