use super::*;

#[test]
fn a_host_with_no_way_to_launch_a_detached_process_says_so_rather_than_failing_obscurely() {
    let launched = futures_executor::block_on(NoHostLauncher.launch(&["--trogonai-internal"]));
    assert_eq!(launched.err(), Some(HostLaunchError::Unsupported));
}
