use super::*;

#[test]
fn a_variable_the_process_was_never_given_reads_as_unset() {
    assert_eq!(
        ProcessEnvironment.var("TROGONAI_A_VARIABLE_NOTHING_WOULD_EVER_SET"),
        None
    );
}

#[test]
fn a_variable_every_process_is_given_reads_as_set() {
    assert!(
        ProcessEnvironment.var("PATH").is_some(),
        "a process with no PATH could not have run this test"
    );
}

#[test]
fn a_process_snapshot_owns_the_same_visible_bindings_as_lookup() {
    let snapshot = ProcessEnvironment
        .snapshot()
        .expect("the process environment is available");
    assert_eq!(
        snapshot.get("PATH").map(String::as_str),
        ProcessEnvironment.var("PATH").as_deref()
    );
}
