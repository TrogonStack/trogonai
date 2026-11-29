use super::*;

#[test]
fn a_terminal_this_test_process_may_not_even_have_is_reported_rather_than_panicked_over() {
    // A test process's stdin and stdout are usually pipes, so this only
    // pins that the seam reaches the ioctl and answers either way; the
    // rows and columns of whatever ran this are not something to assert.
    for stream in [TerminalStream::StandardInput, TerminalStream::StandardOutput] {
        match NativeTerminalWindow::new().size(stream) {
            Ok(size) => {
                assert!(size.rows() > 0 && size.cols() > 0);
            }
            Err(error) => {
                assert_eq!(error, TerminalWindowError::UnableToReadTerminalSize);
            }
        }
    }
}
