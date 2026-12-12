use super::events_stream_config;

#[test]
fn the_files_events_stream_never_enables_direct_or_mirror_reads() {
    let config = events_stream_config().expect("the files events stream config");

    assert!(!config.allow_direct, "a query must not read through direct get");
    assert!(
        !config.mirror_direct,
        "a query must not read from a mirror that can lag the stream"
    );
}
