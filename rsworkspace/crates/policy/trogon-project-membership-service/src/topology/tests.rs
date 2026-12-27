use super::*;

#[test]
fn the_events_stream_refuses_deletes_and_purges() {
    let config = events_stream_config().unwrap();
    assert_eq!(config.name, EVENTS_STREAM);
    assert_eq!(config.subjects, vec![EVENTS_SUBJECTS.to_owned()]);
    assert!(config.deny_delete && config.deny_purge && config.allow_atomic_publish);
    assert!(!config.allow_direct);
}
