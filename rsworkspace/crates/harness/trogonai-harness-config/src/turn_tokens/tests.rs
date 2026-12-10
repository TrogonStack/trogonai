use super::*;

fn up_to(count: u64) -> MaxTurnTokens {
    MaxTurnTokens::from_count(count)
}

#[test]
fn a_turn_nobody_capped_spends_what_it_needs() {
    assert_eq!(MaxTurnTokens::default(), MaxTurnTokens::Unbounded);
    assert_eq!(MaxTurnTokens::from_count(0), MaxTurnTokens::Unbounded);
    assert_eq!(MaxTurnTokens::Unbounded.count(), 0);
    assert!(MaxTurnTokens::Unbounded.allows_more(u64::MAX));
}

#[test]
fn a_capped_turn_may_go_on_only_while_it_is_under_the_cap() {
    assert!(up_to(1000).allows_more(0));
    assert!(up_to(1000).allows_more(999));
    assert!(!up_to(1000).allows_more(1000));
    assert!(!up_to(1000).allows_more(1400));
    assert_eq!(up_to(1000).count(), 1000);
}

#[test]
fn a_typed_cap_is_read_through_blanks() {
    assert_eq!(MaxTurnTokens::parse("0"), Some(MaxTurnTokens::Unbounded));
    assert_eq!(MaxTurnTokens::parse(" \t200000\n"), Some(up_to(200_000)));
}

#[test]
fn text_that_is_not_a_count_leaves_the_cap_unsaid() {
    assert_eq!(MaxTurnTokens::parse(""), None);
    assert_eq!(MaxTurnTokens::parse("  "), None);
    assert_eq!(MaxTurnTokens::parse("-1"), None);
    assert_eq!(MaxTurnTokens::parse("10k"), None);
}

#[test]
fn an_override_for_this_run_outranks_what_was_configured() {
    assert_eq!(
        MaxTurnTokens::resolve(None, MaxTurnTokens::Unbounded, None),
        MaxTurnTokens::Unbounded
    );
    assert_eq!(
        MaxTurnTokens::resolve(Some(up_to(500)), MaxTurnTokens::Unbounded, None),
        up_to(500)
    );
    assert_eq!(
        MaxTurnTokens::resolve(Some(up_to(500)), MaxTurnTokens::Unbounded, Some("900")),
        up_to(900)
    );
    assert_eq!(
        MaxTurnTokens::resolve(Some(up_to(500)), MaxTurnTokens::Unbounded, Some("0")),
        MaxTurnTokens::Unbounded
    );
    assert_eq!(
        MaxTurnTokens::resolve(Some(up_to(500)), MaxTurnTokens::Unbounded, Some("lots")),
        up_to(500)
    );
}

#[test]
fn a_session_ceiling_is_read_and_checked_the_way_a_turn_budget_is() {
    assert_eq!(MaxSessionTokens::from_count(0), MaxSessionTokens::Unbounded);
    assert_eq!(
        MaxSessionTokens::parse(" 1500\n"),
        Some(MaxSessionTokens::from_count(1500))
    );
    assert!(MaxSessionTokens::from_count(1500).allows_more(1499));
    assert!(!MaxSessionTokens::from_count(1500).allows_more(1500));
    assert_eq!(
        MaxSessionTokens::resolve(
            Some(MaxSessionTokens::from_count(3)),
            MaxSessionTokens::Unbounded,
            Some("7000")
        ),
        MaxSessionTokens::from_count(7000)
    );
}
