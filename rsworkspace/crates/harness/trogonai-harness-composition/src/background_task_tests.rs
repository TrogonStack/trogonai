use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::BackgroundTask;

#[test]
fn a_spawned_task_starts_pending_and_becomes_ready() {
    let task = BackgroundTask::spawn(|| {
        std::thread::sleep(Duration::from_millis(20));
        42
    });
    assert!(!task.is_ready());
    assert_eq!(task.join(), 42);
}

#[test]
fn an_already_known_value_is_ready_immediately() {
    let task = BackgroundTask::ready("welcome".to_owned());
    assert!(task.is_ready());
    let Ok(value) = task.try_take() else {
        panic!("a task constructed with `ready` must already be ready");
    };
    assert_eq!(value, "welcome".to_owned());
}

#[test]
fn taking_a_still_running_task_returns_it_unchanged() {
    let task = BackgroundTask::spawn(|| {
        std::thread::sleep(Duration::from_millis(50));
        7
    });
    let task = match task.try_take() {
        Ok(_) => panic!("task finished before the sleep could have elapsed"),
        Err(task) => task,
    };
    assert_eq!(task.join(), 7);
}

#[test]
fn dropping_an_unfinished_task_joins_its_thread_instead_of_abandoning_it() {
    let observed = Arc::new(AtomicBool::new(false));
    let observed_in_thread = Arc::clone(&observed);
    let task = BackgroundTask::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        observed_in_thread.store(true, Ordering::Release);
    });
    drop(task);
    assert!(
        observed.load(Ordering::Acquire),
        "drop must join the thread, a Keychain read cannot be cancelled mid-flight"
    );
}
