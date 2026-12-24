use super::*;
use crate::scratch::TempTree;

#[test]
fn a_log_is_opened_through_directories_that_did_not_exist_yet() {
    let tree = TempTree::new("trace-parents");
    let path = tree.path("a/b/c/trogonai-trace.log");
    let sink = FileTraceSink::create(&path).expect("the log is creatable");
    sink.write_line("first\n");
    assert_eq!(fs::read_to_string(&path).expect("the log exists"), "first\n");
}

#[test]
fn lines_are_appended_rather_than_replacing_each_other() {
    let tree = TempTree::new("trace-append");
    let sink = FileTraceSink::create(tree.path("trogonai-trace.log")).expect("the log is creatable");
    sink.write_line("first\n");
    sink.write_line("second\n");
    assert_eq!(
        fs::read_to_string(sink.path()).expect("the log exists"),
        "first\nsecond\n"
    );
}

#[test]
fn a_second_run_appends_to_what_the_first_run_left() {
    let tree = TempTree::new("trace-reopen");
    let path = tree.path("trogonai-trace.log");
    FileTraceSink::create(&path)
        .expect("the log is creatable")
        .write_line("from the first run\n");
    FileTraceSink::create(&path)
        .expect("the log reopens")
        .write_line("from the second\n");
    assert_eq!(
        fs::read_to_string(&path).expect("the log exists"),
        "from the first run\nfrom the second\n"
    );
}

#[test]
fn a_log_past_the_ceiling_is_started_over_when_it_is_opened() {
    let tree = TempTree::new("trace-rotate");
    let path = tree.path("trogonai-trace.log");
    fs::write(&path, "aaaa").expect("the log is writable");

    let sink = FileTraceSink::open(&path, LogRotation::new(3)).expect("the log reopens");
    sink.write_line("after\n");
    assert_eq!(fs::read_to_string(&path).expect("the log exists"), "after\n");
}

#[test]
fn a_log_exactly_at_the_ceiling_keeps_what_it_already_carries() {
    let tree = TempTree::new("trace-ceiling");
    let path = tree.path("trogonai-trace.log");
    fs::write(&path, "aaa").expect("the log is writable");

    let sink = FileTraceSink::open(&path, LogRotation::new(3)).expect("the log reopens");
    sink.write_line("after\n");
    assert_eq!(fs::read_to_string(&path).expect("the log exists"), "aaaafter\n");
}

#[test]
fn a_log_that_grows_past_the_ceiling_mid_run_is_left_alone() {
    let tree = TempTree::new("trace-midrun");
    let sink = FileTraceSink::open(tree.path("trogonai-trace.log"), LogRotation::new(3)).expect("creatable");
    sink.write_line("first\n");
    sink.write_line("second\n");
    assert_eq!(
        fs::read_to_string(sink.path()).expect("the log exists"),
        "first\nsecond\n"
    );
}

#[test]
fn a_line_that_cannot_be_written_is_dropped_rather_than_reported() {
    let tree = TempTree::new("trace-unwritable");
    let sink = FileTraceSink::create(tree.path("trogonai-trace.log")).expect("the log is creatable");
    fs::remove_dir_all(tree.root()).expect("the tree is removable");
    sink.write_line("nowhere\n");
}
