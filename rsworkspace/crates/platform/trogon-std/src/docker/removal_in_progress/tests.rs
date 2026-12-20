use super::*;

fn answered(status_code: u16, message: &str) -> Error {
    DockerResponseServerError {
        status_code,
        message: message.to_owned(),
    }
}

#[test]
fn dockers_409_about_a_removal_is_one_in_progress() {
    let error = answered(409, "removal of container 4f0c is already in progress");
    assert!(is_removal_in_progress(&error));
}

#[test]
fn another_conflict_or_status_is_not() {
    for (status_code, message) in [
        (
            409,
            "cannot remove container \"4f0c\": container is running: stop the container before removing or force remove",
        ),
        (500, "removal of container 4f0c is already in progress"),
        (404, "No such container: 4f0c"),
    ] {
        assert!(
            !is_removal_in_progress(&answered(status_code, message)),
            "{status_code} {message}"
        );
    }
}
