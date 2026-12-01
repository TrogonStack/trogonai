use super::*;

#[test]
fn toggling_echo_on_whatever_this_process_inherited_as_stdout_does_not_panic() {
    // A test process's stdout is not necessarily a terminal at all, so
    // this only pins that the seam reaches the platform call and reports
    // back rather than panicking; `crate::pty`'s own tests pin the ioctl
    // itself against a real pty.
    let _ = NativeTerminalEcho::new().set_echo(true);
    let _ = NativeTerminalEcho::new().set_echo(false);
}
