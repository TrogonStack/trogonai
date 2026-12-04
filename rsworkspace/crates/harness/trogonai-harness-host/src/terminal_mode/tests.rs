use super::*;

#[test]
fn a_host_with_no_terminal_of_its_own_says_so_rather_than_pretending_to_be_interactive() {
    assert_eq!(
        NoTerminalMode.ensure_interactive().err(),
        Some(TerminalModeError::Unsupported)
    );
    assert!(matches!(
        NoTerminalMode.enter_raw().err(),
        Some(TerminalModeError::Unsupported)
    ));
}

#[cfg(feature = "memory")]
#[test]
fn a_terminal_that_is_already_raw_still_reports_leaving_and_retaking_it() {
    let mut raw = AlwaysRawTerminalMode
        .enter_raw()
        .expect("an always-raw terminal enters raw mode");
    assert!(raw.is_raw());
    raw.restore().expect("leaving raw mode always succeeds here");
    assert!(!raw.is_raw());
    raw.reapply().expect("retaking raw mode always succeeds here");
    assert!(raw.is_raw());
}
