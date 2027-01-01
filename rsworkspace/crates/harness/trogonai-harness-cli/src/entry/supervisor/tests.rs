use super::*;
use trogonai_harness_host::env::MapEnvironment;

#[test]
fn a_native_turn_with_only_a_hosted_policy_gets_the_default_process_deadline() {
    let native = MapEnvironment::new();
    assert_eq!(process_timeout(&native), Ok(None));
    let selected = native.with(HOSTED_POLICY_VARIABLE, "/policy.wasm");
    assert_eq!(process_timeout(&selected), Ok(Some(Duration::from_secs(20 * 60))));
    let explicit = selected.with(HOSTED_PROCESS_TIMEOUT, "250");
    assert_eq!(process_timeout(&explicit), Ok(Some(Duration::from_millis(250))));
}
