use super::*;

fn up_to(count: usize) -> MaxAgentSteps {
    MaxAgentSteps::from_count(count)
}

#[test]
fn the_tighter_of_two_caps_is_the_smaller_count() {
    assert_eq!(up_to(3).tighter(up_to(8)), up_to(3));
    assert_eq!(up_to(8).tighter(up_to(3)), up_to(3));
}

#[test]
fn having_no_cap_never_loosens_one_that_exists() {
    assert_eq!(MaxAgentSteps::Unbounded.tighter(up_to(4)), up_to(4));
    assert_eq!(up_to(4).tighter(MaxAgentSteps::Unbounded), up_to(4));
    assert_eq!(
        MaxAgentSteps::Unbounded.tighter(MaxAgentSteps::Unbounded),
        MaxAgentSteps::Unbounded
    );
}

#[test]
fn a_child_nobody_capped_gets_a_hundred_steps() {
    assert_eq!(DEFAULT_SUBAGENT_STEPS, up_to(100));
}

#[test]
fn a_run_nobody_capped_is_unbounded() {
    assert_eq!(MaxAgentSteps::default(), MaxAgentSteps::Unbounded);
    assert_eq!(MaxAgentSteps::from_count(0), MaxAgentSteps::Unbounded);
    assert_eq!(MaxAgentSteps::Unbounded.count(), 0);
}

#[test]
fn a_cap_of_zero_is_a_deliberate_unbinding_and_not_a_missing_answer() {
    assert_eq!(
        MaxAgentSteps::resolve(Some(up_to(0)), up_to(25), None),
        MaxAgentSteps::Unbounded
    );
    assert_eq!(MaxAgentSteps::resolve(None, up_to(25), None), up_to(25));
    assert_eq!(MaxAgentSteps::resolve(Some(up_to(50)), up_to(25), None), up_to(50));
}

#[test]
fn a_typed_cap_is_read_through_blanks() {
    assert_eq!(MaxAgentSteps::parse("0"), Some(MaxAgentSteps::Unbounded));
    assert_eq!(MaxAgentSteps::parse("24"), Some(up_to(24)));
    assert_eq!(MaxAgentSteps::parse(" \t42\n"), Some(up_to(42)));
}

#[test]
fn text_that_is_not_a_count_leaves_the_cap_unsaid() {
    assert_eq!(MaxAgentSteps::parse(""), None);
    assert_eq!(MaxAgentSteps::parse("  \t\n"), None);
    assert_eq!(MaxAgentSteps::parse("abc"), None);
    assert_eq!(MaxAgentSteps::parse("-1"), None);
    assert_eq!(MaxAgentSteps::parse("12 steps"), None);
}

#[test]
fn an_override_for_this_run_outranks_what_was_configured_for_every_run() {
    assert_eq!(
        MaxAgentSteps::resolve(None, MaxAgentSteps::default(), None),
        MaxAgentSteps::Unbounded
    );
    assert_eq!(MaxAgentSteps::resolve(None, up_to(0), Some("24")), up_to(24));
    assert_eq!(
        MaxAgentSteps::resolve(Some(up_to(24)), up_to(8), Some("0")),
        MaxAgentSteps::Unbounded
    );
}

#[test]
fn an_override_that_is_not_a_count_changes_nothing() {
    assert_eq!(
        MaxAgentSteps::resolve(Some(up_to(24)), up_to(8), Some("invalid")),
        up_to(24)
    );
    assert_eq!(
        MaxAgentSteps::resolve(Some(up_to(24)), up_to(8), Some("  \t\n")),
        up_to(24)
    );
    assert_eq!(MaxAgentSteps::resolve(None, up_to(8), Some("nope")), up_to(8));
}

#[test]
fn a_capped_run_stops_on_the_step_that_reaches_the_cap() {
    assert!(MaxAgentSteps::Unbounded.allows_step(0));
    assert!(MaxAgentSteps::Unbounded.allows_step(25));
    assert!(up_to(2).allows_step(0));
    assert!(up_to(2).allows_step(1));
    assert!(!up_to(2).allows_step(2));
    assert!(!up_to(2).allows_step(9));
}
