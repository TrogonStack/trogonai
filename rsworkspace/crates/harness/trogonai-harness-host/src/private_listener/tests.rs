use super::*;

#[test]
fn a_host_with_no_local_sockets_says_so_rather_than_failing_obscurely() {
    let bound = futures_executor::block_on(NoPrivateListeners.bind(Path::new("/tmp/trogonai-control.sock")));
    assert_eq!(bound.err(), Some(PrivateListenerError::Unsupported));
}

#[test]
fn a_host_with_no_local_sockets_refuses_a_dial_the_same_way_it_refuses_a_bind() {
    let dialed = futures_executor::block_on(
        NoPrivateListeners.connect(Path::new("/tmp/trogonai-control.sock"), Duration::from_millis(1)),
    );
    assert_eq!(dialed.err(), Some(PrivateListenerError::Unsupported));
}
