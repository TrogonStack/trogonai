use super::*;

/// An environment that answers from a fixed list.
struct Described(Vec<(&'static str, &'static str)>);

impl Environment for Described {
    fn var(&self, name: &str) -> Option<String> {
        self.0
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    }
}

#[test]
fn a_configured_environment_describes_an_endpoint_and_a_bare_one_does_not() {
    let configured = Described(vec![
        ("HERDR_SOCKET_PATH", "/tmp/herdr.sock"),
        ("HERDR_PANE_ID", "w1:p1"),
    ]);
    let endpoint = Endpoint::from_env(&configured).expect("the environment names both ends");
    assert_eq!(endpoint.socket_path(), Path::new("/tmp/herdr.sock"));
    assert_eq!(endpoint.pane_id(), "w1:p1");

    assert!(Endpoint::from_env(&Described(Vec::new())).is_none());
}

#[test]
fn a_person_who_opted_out_gets_no_endpoint_however_well_the_rest_is_set() {
    let opted_out = Described(vec![
        ("TROGONAI_AGENT_HERDR", "0"),
        ("HERDR_SOCKET_PATH", "/tmp/herdr.sock"),
        ("HERDR_PANE_ID", "w1:p1"),
    ]);
    assert!(Endpoint::from_env(&opted_out).is_none());
}

#[test]
fn both_ends_of_the_conversation_have_to_be_named_before_anything_is_said() {
    assert!(Endpoint::new(None, Some("/tmp/herdr.sock"), Some("w1:p1")).is_some());
    assert!(Endpoint::new(None, None, Some("w1:p1")).is_none());
    assert!(Endpoint::new(None, Some("/tmp/herdr.sock"), None).is_none());
    assert!(Endpoint::new(None, Some(""), Some("w1:p1")).is_none());
    assert!(Endpoint::new(None, Some("/tmp/herdr.sock"), Some("")).is_none());
}

#[test]
fn a_person_can_turn_it_off_however_well_the_rest_is_configured() {
    for opt_out in ["0", "false", "FALSE"] {
        assert!(
            Endpoint::new(Some(opt_out), Some("/tmp/herdr.sock"), Some("w1:p1")).is_none(),
            "{opt_out}"
        );
    }
    assert!(Endpoint::new(Some("1"), Some("/tmp/herdr.sock"), Some("w1:p1")).is_some());
}

#[test]
fn an_endpoint_keeps_what_it_was_told_to_talk_to() {
    let endpoint = Endpoint::new(None, Some("/tmp/herdr.sock"), Some("w1:p1")).expect("both ends were named");
    assert_eq!(endpoint.socket_path().to_str(), Some("/tmp/herdr.sock"));
    assert_eq!(endpoint.pane_id(), "w1:p1");
}
