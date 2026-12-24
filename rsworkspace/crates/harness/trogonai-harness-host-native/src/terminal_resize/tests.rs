use super::*;

#[test]
fn a_watch_starts_with_no_resize_to_report_and_reports_a_raised_one_once() {
    let mut resizes = NativeTerminalResize::new()
        .watch()
        .expect("SIGWINCH is registrable on every platform this builds for");
    assert!(!resizes.take_resized());

    signal_hook::low_level::raise(SIGWINCH).expect("SIGWINCH can be raised at this process");
    assert!(resizes.take_resized());
    assert!(!resizes.take_resized());
}
