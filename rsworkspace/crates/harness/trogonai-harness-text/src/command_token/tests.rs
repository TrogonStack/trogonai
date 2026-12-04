use super::*;

#[test]
fn a_line_that_is_only_the_token_invokes_it() {
    assert!(invokes("/model", "/model"));
    assert!(invokes_with_arguments("/model", "/model"));
}

#[test]
fn trailing_blanks_do_not_stop_a_line_from_invoking_a_command() {
    assert!(invokes("/m  ", "/m"));
    assert!(invokes("/m\t", "/m"));
}

#[test]
fn a_line_that_ended_is_not_a_line_with_a_trailing_space() {
    assert!(!invokes("/m\n", "/m"));
    assert!(!invokes("/m \n", "/m"));
    assert!(!invokes_with_arguments("/m\nmodel-id", "/m"));
}

#[test]
fn leading_blanks_are_left_for_the_caller_to_decide_about() {
    assert!(!invokes(" /m", "/m"));
    assert!(!invokes_with_arguments(" /m x", "/m"));
}

#[test]
fn a_longer_command_is_not_an_invocation_of_the_shorter_one_it_starts_with() {
    assert!(!invokes("/models", "/model"));
    assert!(!invokes_with_arguments("/models", "/model"));
    assert!(!invokes_with_arguments("/models list", "/model"));
}

#[test]
fn a_two_word_command_matches_before_its_first_word_would() {
    assert!(invokes_with_arguments("/background stop last", "/background stop"));
    assert!(invokes_with_arguments("/background stop last", "/background"));
}

#[test]
fn arguments_are_recognized_after_either_kind_of_blank() {
    assert!(invokes_with_arguments("/model model-id", "/model"));
    assert!(invokes_with_arguments("/model\tmodel-id", "/model"));
    assert!(!invokes("/model model-id", "/model"));
}
