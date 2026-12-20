use bollard::models::ContainerStateStatusEnum;

use super::*;

fn rejected(reply: &str) -> Option<Error> {
    let error = serde_json::from_str::<ContainerStateStatusEnum>(reply).err()?;
    Some(Error::JsonDataError {
        message: error.to_string(),
        column: error.column(),
    })
}

#[test]
fn podmans_own_states_are_unknown() {
    for state in [r#""stopping""#, r#""stopped""#] {
        assert!(rejected(state).is_some_and(|error| in_unknown_state(&error)), "{state}");
    }
}

#[test]
fn a_broken_reply_is_not_an_unknown_state() {
    assert!(rejected("{").is_some_and(|error| !in_unknown_state(&error)));
}

#[test]
fn an_engine_refusal_is_not_an_unknown_state() {
    let refused = Error::DockerResponseServerError {
        status_code: 500,
        message: "unknown variant".to_owned(),
    };
    assert!(!in_unknown_state(&refused));
}
