use super::*;

fn session(id: &str) -> SessionId {
    SessionId::new(id).expect("a valid session id")
}

#[test]
fn a_child_nobody_finished_has_no_remembered_outcome() {
    let cache = CompletionCache::new();
    assert!(cache.is_empty());
    assert_eq!(cache.get(&session("child-1")), None);
}

#[test]
fn an_outcome_that_was_taken_is_not_there_to_be_taken_again() {
    let mut cache = CompletionCache::new();
    cache.cache(session("child-1"), ChildResult::Completed);

    assert_eq!(cache.take(&session("child-1")), Some(ChildResult::Completed));
    assert_eq!(cache.take(&session("child-1")), None);
    assert!(cache.is_empty());
}

#[test]
fn reading_an_outcome_leaves_it_where_it_was() {
    let mut cache = CompletionCache::new();
    cache.cache(session("child-1"), ChildResult::Failed);

    assert_eq!(cache.get(&session("child-1")), Some(ChildResult::Failed));
    assert_eq!(cache.get(&session("child-1")), Some(ChildResult::Failed));
    assert_eq!(cache.len(), 1);
}

#[test]
fn dropping_an_outcome_forgets_it_without_reporting_it() {
    let mut cache = CompletionCache::new();
    cache.cache(session("child-1"), ChildResult::Cancelled);

    cache.drop_for(&session("child-1"));
    assert_eq!(cache.get(&session("child-1")), None);
}

#[test]
fn dropping_an_outcome_for_a_child_that_has_none_changes_nothing() {
    let mut cache = CompletionCache::new();
    cache.cache(session("child-1"), ChildResult::Idle);

    cache.drop_for(&session("child-2"));
    assert_eq!(cache.get(&session("child-1")), Some(ChildResult::Idle));
    assert_eq!(cache.len(), 1);
}

#[test]
fn remembering_more_children_than_fit_forgets_the_oldest_of_them() {
    let mut cache = CompletionCache::new();
    for index in 0..COMPLETION_CAPACITY {
        cache.cache(session(&format!("child-{index}")), ChildResult::Completed);
    }
    assert_eq!(cache.len(), COMPLETION_CAPACITY);

    cache.cache(session("child-last"), ChildResult::Failed);

    assert_eq!(cache.len(), COMPLETION_CAPACITY);
    assert_eq!(cache.get(&session("child-0")), None);
    assert_eq!(cache.get(&session("child-1")), Some(ChildResult::Completed));
    assert_eq!(cache.get(&session("child-last")), Some(ChildResult::Failed));
}

#[test]
fn a_child_is_never_cached_twice_so_the_newest_outcome_is_the_one_read() {
    // The owner drops a child's cached outcome before it reuses or creates that child's
    // slot, and the reaper is the only writer, so one child has at most one entry.
    let mut cache = CompletionCache::new();
    cache.cache(session("child-1"), ChildResult::Failed);

    cache.drop_for(&session("child-1"));
    cache.cache(session("child-1"), ChildResult::Completed);

    assert_eq!(cache.len(), 1);
    assert_eq!(cache.get(&session("child-1")), Some(ChildResult::Completed));
}

#[test]
fn every_remembered_outcome_is_offered_in_the_order_it_was_remembered() {
    let mut cache = CompletionCache::new();
    cache.cache(session("child-1"), ChildResult::Completed);
    cache.cache(session("child-2"), ChildResult::ExternalBusy);

    let seen: Vec<_> = cache
        .iter()
        .map(|(child_id, result)| (child_id.as_str().to_owned(), result))
        .collect();

    assert_eq!(
        seen,
        vec![
            ("child-1".to_owned(), ChildResult::Completed),
            ("child-2".to_owned(), ChildResult::ExternalBusy),
        ]
    );
}

#[test]
fn asking_whether_any_remembered_outcome_is_of_one_kind_is_not_asking_for_a_childs_outcome() {
    // `Owner::external_busy` scans for an entry that is both for the child
    // and external-busy. `get` would answer with the child's first entry
    // whatever kind it is, which is the same answer only while a child
    // holds at most one entry. The scan does not depend on that.
    let mut cache = CompletionCache::new();
    cache.cache(session("child-1"), ChildResult::Completed);

    assert!(
        !cache
            .iter()
            .any(|(child_id, result)| child_id.as_str() == "child-1" && result == ChildResult::ExternalBusy)
    );
    assert_eq!(cache.get(&session("child-1")), Some(ChildResult::Completed));
}

#[test]
fn one_pass_either_goes_round_again_or_says_what_the_run_came_to() {
    assert_eq!(OneResult::MoreWork, OneResult::MoreWork);
    assert_ne!(
        OneResult::Child(ChildResult::Idle),
        OneResult::Child(ChildResult::Completed)
    );
}
