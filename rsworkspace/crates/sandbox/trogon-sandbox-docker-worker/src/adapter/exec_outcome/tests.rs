use super::*;

/// States as Docker 29.10.2 and Podman 4.9.3 report them.
#[test]
fn only_an_exec_that_ended_has_an_exit_code() {
    let state = |running, exit_code, pid, can_remove| {
        ended_exit_code(&ExecInspectResponse {
            running: Some(running),
            exit_code,
            pid: Some(pid),
            can_remove: Some(can_remove),
            ..Default::default()
        })
    };
    assert_eq!(state(false, None, 0, false), None, "Docker, not started");
    assert_eq!(state(true, None, 4242, false), None, "Docker, running");
    assert_eq!(state(false, Some(0), 4242, false), Some(0), "Docker, exited 0");
    assert_eq!(state(false, Some(127), 0, false), Some(127), "Docker, failed to start");
    assert_eq!(state(false, Some(0), 0, false), None, "Podman, not started");
    assert_eq!(state(true, Some(0), 4242, false), None, "Podman, running");
    assert_eq!(state(false, Some(0), 0, true), Some(0), "Podman, exited 0");
    assert_eq!(state(false, Some(3), 0, true), Some(3), "Podman, exited 3");
}
