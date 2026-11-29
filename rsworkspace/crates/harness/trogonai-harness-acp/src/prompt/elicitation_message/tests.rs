use trogonai_harness_mcp::elicitation::Wire;

use super::*;

fn asked(mode: Mode, message: &str, url_host: Option<&str>) -> Request {
    Request {
        wire: Wire::Acp,
        mode,
        message: message.to_owned(),
        raw_params_json: "{}".to_owned(),
        requested_schema_json: None,
        url: None,
        url_host: url_host.map(str::to_owned),
        elicitation_id: None,
    }
}

#[test]
fn a_form_says_which_server_wants_it_filled_in() {
    let request = asked(Mode::Form, "Pick a branch.", None);
    assert_eq!(
        "Trogonai received a form request from MCP server github. Pick a branch.",
        acp_elicitation_message("github", &request).expect("a form has a wording")
    );
}

#[test]
fn a_url_names_the_host_the_person_would_be_visiting() {
    let request = asked(Mode::Url, "Sign in to continue.", Some("github.com"));
    assert_eq!(
        "Trogonai received a URL request from MCP server github for host github.com. Sign in to continue.",
        acp_elicitation_message("github", &request).expect("a url has a wording")
    );
}

#[test]
fn a_url_that_arrived_without_a_host_still_says_so_rather_than_leaving_a_gap() {
    let request = asked(Mode::Url, "Sign in to continue.", None);
    assert_eq!(
        "Trogonai received a URL request from MCP server github for host unknown. Sign in to continue.",
        acp_elicitation_message("github", &request).expect("a url has a wording")
    );
}

#[test]
fn a_host_is_only_shown_for_the_mode_that_has_one() {
    let request = asked(Mode::Form, "Pick a branch.", Some("github.com"));
    let message = acp_elicitation_message("github", &request).expect("a form has a wording");
    assert!(
        !message.contains("github.com"),
        "a form request carries no host to warn about: {message}"
    );
}

#[test]
fn a_mode_this_build_does_not_offer_is_refused_rather_than_worded() {
    let request = asked(Mode::Unknown, "Do something.", None);
    assert_eq!(Err(Error::UnsupportedMode), acp_elicitation_message("github", &request));
}

#[test]
fn the_server_name_is_shown_as_it_was_given() {
    let request = asked(Mode::Form, "Pick a branch.", None);
    let message = acp_elicitation_message("my server", &request).expect("a form has a wording");
    assert!(
        message.contains("MCP server my server."),
        "the name is not reshaped on its way to the client: {message}"
    );
}
