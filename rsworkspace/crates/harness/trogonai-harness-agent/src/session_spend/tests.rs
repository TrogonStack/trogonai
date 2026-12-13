use super::*;

fn reported(input: u64, output: u64) -> ProviderUsage {
    ProviderUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_read_tokens: Some(input),
        ..ProviderUsage::default()
    }
}

#[test]
fn a_session_counts_input_and_output_and_not_the_cache_breakdown() {
    let tokens = SessionTokens::starting_at(100);
    tokens.add(reported(700, 300));
    tokens.add(ProviderUsage::default());
    assert_eq!(tokens.spent(), 1100);
}

#[test]
fn a_resumed_session_starts_from_every_reply_it_persisted() {
    let mut replies = ReplyUsageState::default();
    for byte in [1, 2] {
        replies
            .record(trogonai_harness_session::reply_usage::ReplyUsage {
                id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([byte; 16]),
                usage: reported(700, 300),
            })
            .expect("distinct receipts");
    }
    assert_eq!(SessionTokens::from_persisted(&replies).spent(), 2000);
    assert_eq!(SessionTokens::from_persisted(&ReplyUsageState::default()).spent(), 0);
}

fn ceiling(count: u64) -> MaxSessionTokens {
    MaxSessionTokens::from_count(count)
}

#[test]
fn a_grandchilds_reply_is_charged_to_its_parent_and_to_the_root() {
    let root = SessionTokens::default();
    let child = SessionTokens::default();
    let grandchild = SessionTokens::default();
    let root_budget = SessionBudget::new(&root, MaxSessionTokens::Unbounded, None);
    let child_budget = SessionBudget::new(&child, MaxSessionTokens::Unbounded, Some(&root_budget));
    let grandchild_budget = SessionBudget::new(&grandchild, MaxSessionTokens::Unbounded, Some(&child_budget));

    grandchild_budget.charge(reported(700, 300));
    child_budget.charge(reported(50, 50));
    root_budget.charge(reported(5, 5));

    assert_eq!(grandchild.spent(), 1000);
    assert_eq!(child.spent(), 1100);
    assert_eq!(child.spent_by_children(), 1000);
    assert_eq!(root.spent(), 1110);
    assert_eq!(root.spent_by_children(), 1100);
}

#[test]
fn a_grandchild_stops_once_the_root_reaches_its_ceiling() {
    let root = SessionTokens::starting_at(900);
    let child = SessionTokens::default();
    let grandchild = SessionTokens::default();
    let root_budget = SessionBudget::new(&root, ceiling(1500), None);
    let child_budget = SessionBudget::new(&child, MaxSessionTokens::Unbounded, Some(&root_budget));
    let grandchild_budget = SessionBudget::new(&grandchild, MaxSessionTokens::Unbounded, Some(&child_budget));
    assert!(grandchild_budget.allows_more());

    grandchild_budget.charge(reported(500, 100));

    assert_eq!(
        grandchild_budget.reached(),
        Some(CeilingReached::Ancestor {
            spent: 1500,
            ceiling: 1500
        })
    );
    assert!(!child_budget.allows_more());
    assert_eq!(
        root_budget.reached(),
        Some(CeilingReached::Own {
            spent: 1500,
            ceiling: 1500,
            inside_child: true
        })
    );
}

#[test]
fn a_childs_own_tighter_ceiling_stops_it_and_leaves_its_parent_room() {
    let parent = SessionTokens::default();
    let child = SessionTokens::default();
    let parent_budget = SessionBudget::new(&parent, ceiling(10_000), None);
    let child_budget = SessionBudget::new(&child, ceiling(1000), Some(&parent_budget));

    child_budget.charge(reported(900, 100));

    assert_eq!(
        child_budget.reached(),
        Some(CeilingReached::Own {
            spent: 1000,
            ceiling: 1000,
            inside_child: false
        })
    );
    assert!(parent_budget.allows_more());
}

#[test]
fn a_looser_child_ceiling_does_not_lift_its_parents() {
    let parent = SessionTokens::starting_at(1000);
    let child = SessionTokens::default();
    let parent_budget = SessionBudget::new(&parent, ceiling(1000), None);
    let child_budget = SessionBudget::new(&child, ceiling(1_000_000), Some(&parent_budget));

    assert!(!child_budget.allows_more());
}

#[test]
fn a_parent_that_reached_its_ceiling_with_its_own_replies_was_not_stopped_inside_a_child() {
    let parent = SessionTokens::default();
    let child = SessionTokens::default();
    let parent_budget = SessionBudget::new(&parent, ceiling(1500), None);
    let child_budget = SessionBudget::new(&child, MaxSessionTokens::Unbounded, Some(&parent_budget));

    child_budget.charge(reported(80, 20));
    parent_budget.charge(reported(1400, 100));

    assert_eq!(
        parent_budget.reached(),
        Some(CeilingReached::Own {
            spent: 1600,
            ceiling: 1500,
            inside_child: false
        })
    );
}
