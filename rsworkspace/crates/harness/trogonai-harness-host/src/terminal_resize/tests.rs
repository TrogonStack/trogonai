use super::*;

#[test]
fn a_host_that_never_changes_size_says_so_rather_than_reporting_no_resizes_forever() {
    assert!(matches!(
        NoTerminalResize.watch().err(),
        Some(TerminalResizeError::Unsupported)
    ));
}

#[cfg(feature = "memory")]
#[test]
fn one_raised_resize_is_reported_once_and_then_is_gone() {
    let mut resizes = ScriptedTerminalResizes::default();
    assert!(!resizes.take_resized());
    resizes.raise();
    assert!(resizes.take_resized());
    assert!(!resizes.take_resized());
}
