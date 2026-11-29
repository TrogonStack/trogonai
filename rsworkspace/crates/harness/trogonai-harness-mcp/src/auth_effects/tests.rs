#[test]
fn a_server_on_this_machine_authorizes_by_itself_when_the_variable_says_so() {
    let environment = MapEnvironment::new().with(AUTOMATE_VARIABLE, "1");
    assert!(automated_authorization_enabled(
        "http://127.0.0.1:8931/mcp",
        &environment
    ));
}

#[test]
fn the_variable_is_read_the_way_a_person_would_have_written_it() {
    for value in ["1", "true", "TRUE", "True"] {
        let environment = MapEnvironment::new().with(AUTOMATE_VARIABLE, value);
        assert!(
            automated_authorization_enabled("http://127.0.0.1:8931/mcp", &environment),
            "{value} should turn it on",
        );
    }
    for value in ["0", "false", "yes", ""] {
        let environment = MapEnvironment::new().with(AUTOMATE_VARIABLE, value);
        assert!(
            !automated_authorization_enabled("http://127.0.0.1:8931/mcp", &environment),
            "{value} should leave it off",
        );
    }
}

#[test]
fn a_variable_left_set_never_authorizes_against_a_server_on_the_internet() {
    let environment = MapEnvironment::new().with(AUTOMATE_VARIABLE, "1");
    assert!(!automated_authorization_enabled(
        "https://docs.example.com/mcp",
        &environment
    ));
}

#[test]
fn nothing_is_automated_when_the_variable_was_never_set() {
    assert!(!automated_authorization_enabled(
        "http://127.0.0.1:8931/mcp",
        &MapEnvironment::new()
    ));
}
use trogonai_harness_host::MapEnvironment;

use super::*;

#[test]
fn a_refusal_nobody_is_there_to_answer_asks_for_a_person() {
    assert_eq!(
        auth_rejection_action(false, AuthRetryPolicy::Safe, 0),
        AuthRejectionAction::RequireInteractive,
    );
}

#[test]
fn a_call_that_cannot_be_made_twice_still_leaves_credentials_behind() {
    assert_eq!(
        auth_rejection_action(true, AuthRetryPolicy::Never, 0),
        AuthRejectionAction::AuthorizeWithoutRetry,
    );
}

#[test]
fn a_safe_call_is_authorized_and_made_again() {
    assert_eq!(
        auth_rejection_action(true, AuthRetryPolicy::Safe, 0),
        AuthRejectionAction::AuthorizeAndRetry,
    );
}

#[test]
fn a_call_that_has_been_round_enough_times_stops() {
    assert_eq!(
        auth_rejection_action(true, AuthRetryPolicy::Safe, MAX_SCOPE_REAUTHORIZATIONS),
        AuthRejectionAction::RetryLimit,
    );
}

#[test]
fn only_the_whole_runtimes_authority_may_change_what_everybody_shares() {
    let unrestricted = AuthEffectAccess {
        access: Access::Unrestricted,
        runtime_generation: 1,
        target: Target::ToolServer("docs"),
    };
    assert!(unrestricted.permits_shared_effects());
    let disabled = AuthEffectAccess {
        access: Access::Disabled,
        ..unrestricted
    };
    assert!(!disabled.permits_shared_effects());
}

#[test]
fn a_caller_with_no_authority_is_refused_outright() {
    let disabled = AuthEffectAccess {
        access: Access::Disabled,
        runtime_generation: 1,
        target: Target::ToolServer("docs"),
    };
    assert_eq!(
        futures_executor::block_on(disabled.authorize()).err(),
        Some(AccessError::Denied)
    );
}

#[test]
fn an_unrestricted_caller_reaches_everything() {
    let unrestricted = AuthEffectAccess {
        access: Access::Unrestricted,
        runtime_generation: 1,
        target: Target::ToolServer("docs"),
    };
    assert_eq!(futures_executor::block_on(unrestricted.authorize()), Ok(()));
}
