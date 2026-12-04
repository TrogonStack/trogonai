use super::*;

#[test]
fn a_host_with_no_terminal_of_its_own_says_so_rather_than_guessing_a_size() {
    assert_eq!(
        NoTerminalWindow.size(TerminalStream::StandardOutput).err(),
        Some(TerminalWindowError::Unsupported)
    );
}

#[cfg(feature = "memory")]
#[test]
fn a_terminal_built_at_a_size_reports_that_size_on_either_stream() {
    let size = WindowSize::new(24, 80).expect("24 by 80 is a size");
    let window = FixedTerminalWindow::new(size);
    assert_eq!(window.size(TerminalStream::StandardInput), Ok(size));
    assert_eq!(window.size(TerminalStream::StandardOutput), Ok(size));
}
