use super::*;

#[test]
fn a_host_with_nowhere_to_listen_says_so_rather_than_failing_obscurely() {
    let opened = futures_executor::block_on(NoLoopback.open("/callback", "done"));
    assert_eq!(opened.err(), Some(LoopbackError::Unsupported));
}
