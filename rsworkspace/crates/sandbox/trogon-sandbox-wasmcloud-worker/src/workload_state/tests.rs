use super::*;

#[test]
fn known_states_decode_and_unknown_ones_are_preserved() {
    let running: WorkloadState = serde_json::from_str("\"running\"").expect("decodes");
    assert_eq!(running, WorkloadState::Running);
    let odd: WorkloadState = serde_json::from_str("\"draining\"").expect("decodes");
    assert_eq!(odd, WorkloadState::Other("draining".to_string()));
    assert_eq!(serde_json::to_string(&odd).expect("encodes"), "\"draining\"");
}
