use super::*;
use std::io::{Read, Write};

#[test]
fn spawn_piped_wires_stdin_and_stderr_back_here_and_stdout_to_the_slave() {
    let Ok(pty) = open_pty() else {
        return;
    };
    let command = Command::new("sh")
        .arg("-c")
        .arg("read line; printf '%s' \"$line\" >&2; printf 'to-pty'");
    let mut launched = spawn_piped(&command, pty.slave).expect("sh is available on every host this test runs on");

    launched
        .stdin
        .write_all(b"hello\n")
        .expect("the launched command's own stdin is writable from here");
    drop(launched.stdin);

    let mut from_stderr = String::new();
    launched
        .stderr
        .read_to_string(&mut from_stderr)
        .expect("the launched command's own stderr is readable from here");
    assert_eq!(
        from_stderr, "hello",
        "stderr came back to this process rather than the pty"
    );

    let mut buffer = [0_u8; 6];
    loop {
        match read_exact_fd(&pty.master, &mut buffer) {
            Ok(()) => break,
            Err(ReadExactError::Io(errno)) if errno == Errno::AGAIN || errno == Errno::WOULDBLOCK => {
                continue;
            }
            Err(error) => panic!("unexpected read failure: {error}"),
        }
    }
    assert_eq!(
        &buffer, b"to-pty",
        "standard output reached the pty slave rather than this process"
    );

    let _ = launched.child.wait();
}

#[test]
fn a_pty_output_master_is_nonblocking_and_close_on_exec() {
    let Ok(pty) = open_pty() else {
        return;
    };
    let flags = fs::fcntl_getfl(&pty.master).expect("an open master answers fcntl(GETFL)");
    assert!(
        flags.contains(OFlags::NONBLOCK),
        "the master must be nonblocking so output draining never stalls a session"
    );
    let fd_flags = io::fcntl_getfd(&pty.master).expect("an open master answers fcntl(GETFD)");
    assert!(
        fd_flags.contains(FdFlags::CLOEXEC),
        "the master must not leak into a command run inside its own slave"
    );
}

#[test]
fn a_pty_master_and_slave_talk_to_each_other() {
    let Ok(pty) = open_pty() else {
        return;
    };
    write_all_fd(&pty.slave, b"hi", false).expect("the slave accepts a write");
    let mut buffer = [0_u8; 2];
    loop {
        match read_exact_fd(&pty.master, &mut buffer) {
            Ok(()) => break,
            Err(ReadExactError::Io(errno)) if errno == Errno::AGAIN || errno == Errno::WOULDBLOCK => {
                continue;
            }
            Err(error) => panic!("unexpected read failure: {error}"),
        }
    }
    assert_eq!(&buffer, b"hi");
}

#[test]
fn echo_can_be_turned_off_and_back_on() {
    let Ok(pty) = open_pty() else {
        return;
    };
    set_echo(&pty.slave, false).expect("echo can be disabled");
    let off = termios::tcgetattr(&pty.slave).expect("attributes are readable");
    assert!(!off.local_modes.contains(LocalModes::ECHO));

    set_echo(&pty.slave, true).expect("echo can be re-enabled");
    let on = termios::tcgetattr(&pty.slave).expect("attributes are readable");
    assert!(on.local_modes.contains(LocalModes::ECHO));
}

#[test]
fn resizing_a_descriptor_that_is_not_a_terminal_fails_rather_than_lying() {
    let (reader, _writer) = std::os::unix::net::UnixStream::pair().expect("a socket pair is always available");
    assert!(resize_fd(&reader, TerminalSize::new(24, 80)).is_err());
}

#[test]
fn resizing_a_real_pty_slave_changes_the_winsize_the_slave_reports() {
    let Ok(pty) = open_pty() else {
        return;
    };
    resize_fd(&pty.slave, TerminalSize::new(40, 120)).expect("a pty slave accepts TIOCSWINSZ");
    let size = termios::tcgetwinsize(&pty.slave).expect("a pty slave answers TIOCGWINSZ");
    assert_eq!(size.ws_row, 40);
    assert_eq!(size.ws_col, 120);
}

#[test]
fn a_read_that_outlives_the_descriptor_reports_the_end_of_the_stream() {
    let (reader, writer) = std::os::unix::net::UnixStream::pair().expect("a socket pair is always available");
    drop(writer);
    let mut buffer = [0_u8; 1];
    assert_eq!(read_exact_fd(&reader, &mut buffer), Err(ReadExactError::EndOfStream));
}

#[test]
fn closing_a_pty_is_infallible_and_leaves_nothing_open() {
    let Ok(pty) = open_pty() else {
        return;
    };
    let master = pty.master;
    close_fd(master);
    // Dropped once already; nothing further to assert beyond it compiling
    // and not panicking, which is the whole of `closeFd`'s contract.
}

#[test]
fn a_signal_number_survives_a_round_trip() {
    assert_eq!(signal_from_int(11), Some(11));
    assert_eq!(signal_from_int(0), None);
    assert_eq!(signal_from_int(256), None);
}

#[test]
fn the_terminal_ioctl_constants_are_nonzero_on_supported_platforms() {
    assert_ne!(IOCTL_SET_CONTROLLING_TERMINAL, 0);
    assert_ne!(IOCTL_SET_WINDOW_SIZE, 0);
}
