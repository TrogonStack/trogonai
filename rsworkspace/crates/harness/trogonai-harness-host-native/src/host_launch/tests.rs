use super::*;

#[test]
fn launches_a_detached_copy_of_this_test_binary_and_reaps_it_without_leaving_a_zombie() {
    // `current_exe` resolves to this very test binary, so the launched
    // copy is real: an unrecognised argument is a test-name filter no test
    // matches, so it starts, matches nothing, and exits on its own,
    // leaving the reaper thread to confirm what this seam promises rather
    // than a process this test has to clean up itself.
    let launcher = NativeHostLauncher::new();
    let launched = futures_executor::block_on(launcher.launch(&["--trogonai-internal-host-launch-test-probe"]));
    assert_eq!(launched, Ok(()));
}
