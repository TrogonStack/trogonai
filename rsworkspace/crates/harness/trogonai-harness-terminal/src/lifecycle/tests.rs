use super::*;

#[test]
fn a_session_follows_its_child() {
    assert_eq!(
        Lifecycle::Starting.after(LifecycleEvent::ChildStarted),
        Ok(Lifecycle::Running)
    );
    assert_eq!(
        Lifecycle::Running.after(LifecycleEvent::ChildExited),
        Ok(Lifecycle::Exited)
    );
    assert_eq!(Lifecycle::Running.after(LifecycleEvent::HostLost), Ok(Lifecycle::Lost));
}

#[test]
fn a_child_that_never_ran_can_still_end_or_be_lost() {
    assert_eq!(
        Lifecycle::Starting.after(LifecycleEvent::ChildExited),
        Ok(Lifecycle::Exited)
    );
    assert_eq!(Lifecycle::Starting.after(LifecycleEvent::HostLost), Ok(Lifecycle::Lost));
}

#[test]
fn anything_that_has_not_been_closed_can_be() {
    for state in [
        Lifecycle::Starting,
        Lifecycle::Running,
        Lifecycle::Exited,
        Lifecycle::Lost,
    ] {
        assert_eq!(state.after(LifecycleEvent::Close), Ok(Lifecycle::Closed));
    }
}

#[test]
fn a_child_cannot_start_twice_and_nothing_happens_after_a_close() {
    assert_eq!(
        Lifecycle::Running.after(LifecycleEvent::ChildStarted),
        Err(InvalidLifecycleTransitionError)
    );
    for event in [
        LifecycleEvent::ChildStarted,
        LifecycleEvent::ChildExited,
        LifecycleEvent::HostLost,
    ] {
        assert_eq!(Lifecycle::Exited.after(event), Err(InvalidLifecycleTransitionError));
        assert_eq!(Lifecycle::Lost.after(event), Err(InvalidLifecycleTransitionError));
    }
    for event in [
        LifecycleEvent::ChildStarted,
        LifecycleEvent::ChildExited,
        LifecycleEvent::HostLost,
        LifecycleEvent::Close,
    ] {
        assert_eq!(Lifecycle::Closed.after(event), Err(InvalidLifecycleTransitionError));
    }
}
