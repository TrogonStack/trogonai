use super::Lanes;

#[test]
fn an_idle_key_starts_at_once_and_a_busy_one_queues() {
    let mut lanes = Lanes::default();
    assert_eq!(lanes.push("a", 1), Some(1));
    assert_eq!(lanes.push("b", 2), Some(2), "another key never waits on this one");
    assert_eq!(lanes.push("a", 3), None, "a busy key queues");
    assert_eq!(lanes.push("a", 4), None);

    assert_eq!(lanes.finish(&"a"), Some(3), "a key runs its items in admission order");
    assert_eq!(lanes.finish(&"a"), Some(4));
    assert_eq!(lanes.finish(&"a"), None);
    assert_eq!(lanes.push("a", 5), Some(5), "a drained key is idle again");
}

#[test]
fn every_unfinished_item_is_visible_running_or_queued() {
    let mut lanes = Lanes::default();
    lanes.push("a", 1);
    lanes.push("a", 2);
    lanes.push("b", 3);
    let mut pending: Vec<_> = lanes.iter().copied().collect();
    pending.sort_unstable();
    assert_eq!(pending, [1, 2, 3]);

    lanes.finish(&"a");
    lanes.finish(&"b");
    assert_eq!(lanes.iter().copied().collect::<Vec<_>>(), [2]);
    lanes.finish(&"a");
    assert_eq!(lanes.iter().count(), 0);
}

#[test]
fn finishing_an_unknown_key_is_a_no_op() {
    let mut lanes: Lanes<&str, i32> = Lanes::default();
    assert_eq!(lanes.finish(&"a"), None);
}

#[test]
fn items_pushed_ahead_jump_the_queue_but_keep_their_own_order() {
    let mut lanes = Lanes::default();
    assert_eq!(lanes.push_ahead("a", 1), Some(1), "an idle key starts it at once");
    lanes.push("a", 2);
    assert_eq!(lanes.push_ahead("a", 3), None);
    assert_eq!(lanes.push_ahead("a", 4), None);
    assert_eq!(
        lanes.running(&"a"),
        Some(&1),
        "the running item is the caller's to stop"
    );
    assert_eq!(lanes.running(&"b"), None);

    assert_eq!(lanes.finish(&"a"), Some(3), "pushed ahead of what was waiting");
    assert_eq!(lanes.finish(&"a"), Some(4), "and behind what was pushed ahead first");
    assert_eq!(lanes.push_ahead("a", 5), None);
    assert_eq!(
        lanes.finish(&"a"),
        Some(5),
        "the count of items ahead follows what has run"
    );
    assert_eq!(lanes.finish(&"a"), Some(2), "what was already waiting still runs");
}

#[test]
fn a_waiting_item_moved_ahead_goes_behind_those_already_ahead() {
    let mut lanes = Lanes::default();
    for item in [1, 2, 3] {
        lanes.push("a", item);
    }
    lanes.push_ahead("a", 4);

    lanes.move_ahead(&"a", |item| *item == 3);
    lanes.move_ahead(&"a", |item| *item == 4);
    lanes.move_ahead(&"a", |item| *item == 1);
    lanes.move_ahead(&"b", |_| true);

    assert_eq!(lanes.push_ahead("a", 5), None);
    let mut order = vec![];
    while let Some(next) = lanes.finish(&"a") {
        order.push(next);
    }
    assert_eq!(order, [4, 3, 5, 2], "the running item and one already ahead stay put");
}
