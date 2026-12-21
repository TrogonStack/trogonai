use super::*;

fn frame(kind: LifecycleKind, value: u32) -> LifecycleFrame {
    LifecycleFrame { kind, value }
}

#[test]
fn the_shell_pid_is_the_value_of_the_first_shell_ready_frame() {
    let frames = [
        frame(LifecycleKind::Prepared, 0),
        frame(LifecycleKind::ShellReady, 4242),
        frame(LifecycleKind::CommandStarted, 0),
    ];
    assert_eq!(Some(4242), tmux_shell_pid(&frames));
}

#[test]
fn there_is_no_shell_pid_when_the_shell_never_became_ready() {
    let frames = [
        frame(LifecycleKind::Prepared, 0),
        frame(LifecycleKind::StartupFailed, 0),
    ];
    assert_eq!(None, tmux_shell_pid(&frames));
}

#[test]
fn there_is_no_shell_pid_in_an_empty_history() {
    assert_eq!(None, tmux_shell_pid(&[]));
}

#[test]
fn the_terminal_frame_is_the_first_frame_that_ends_the_lifecycle() {
    let frames = [
        frame(LifecycleKind::Prepared, 0),
        frame(LifecycleKind::ShellReady, 4242),
        frame(LifecycleKind::CommandStarted, 0),
        frame(LifecycleKind::CommandExited, 0),
    ];
    assert_eq!(
        Some(frame(LifecycleKind::CommandExited, 0)),
        tmux_terminal_frame(&frames)
    );
}

#[test]
fn there_is_no_terminal_frame_while_the_shell_is_still_running() {
    let frames = [
        frame(LifecycleKind::Prepared, 0),
        frame(LifecycleKind::ShellReady, 4242),
    ];
    assert_eq!(None, tmux_terminal_frame(&frames));
}

#[test]
fn there_is_no_terminal_frame_in_an_empty_history() {
    assert_eq!(None, tmux_terminal_frame(&[]));
}

#[test]
fn the_startup_frame_count_stops_at_the_first_frame_that_ends_the_lifecycle() {
    let frames = [
        frame(LifecycleKind::Prepared, 0),
        frame(LifecycleKind::ShellReady, 4242),
        frame(LifecycleKind::CommandStarted, 0),
        frame(LifecycleKind::CommandExited, 0),
    ];
    assert_eq!(3, tmux_startup_frame_count(&frames));
}

#[test]
fn the_startup_frame_count_is_the_whole_history_when_nothing_ends_it() {
    let frames = [
        frame(LifecycleKind::Prepared, 0),
        frame(LifecycleKind::ShellReady, 4242),
    ];
    assert_eq!(2, tmux_startup_frame_count(&frames));
}

#[test]
fn the_startup_frame_count_of_an_empty_history_is_zero() {
    assert_eq!(0, tmux_startup_frame_count(&[]));
}
