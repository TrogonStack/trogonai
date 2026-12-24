use super::*;

fn child(name: &str) -> SessionId {
    SessionId::new(name).expect("a session id")
}

#[test]
fn the_place_after_the_last_one_the_cap_allows_is_refused() {
    let running = RunningChildren::new(MaxRunningSubagents::from_count(2));
    let first = running.try_admit().expect("one");
    let second = running.try_admit().expect("two");
    assert!(running.try_admit().is_none());
    drop((first, second));
}

#[test]
fn a_finished_turn_gives_its_place_back() {
    let running = RunningChildren::new(MaxRunningSubagents::from_count(1));
    let held = running.try_admit().expect("the only place");
    held.bind(child("child-a"));
    assert!(running.is_running(&child("child-a")));
    assert!(running.try_admit().is_none());
    drop(held);
    assert!(!running.is_running(&child("child-a")));
    assert_eq!(running.count(), 0);
    assert!(running.try_admit().is_some());
}

#[test]
fn a_cap_of_zero_admits_any_number_of_running_turns() {
    let running = RunningChildren::new(MaxRunningSubagents::from_count(0));
    let held: Vec<_> = (0..64).map(|_| running.try_admit().expect("no cap")).collect();
    assert_eq!(running.count(), 64);
    drop(held);
}

#[test]
fn a_root_nobody_capped_runs_eight_turns_and_refuses_the_ninth() {
    let running = RunningChildren::new(MaxRunningSubagents::default());
    let held: Vec<_> = (0..8)
        .map(|_| running.try_admit().expect("within the default cap"))
        .collect();
    assert!(running.try_admit().is_none());
    drop(held);
}
