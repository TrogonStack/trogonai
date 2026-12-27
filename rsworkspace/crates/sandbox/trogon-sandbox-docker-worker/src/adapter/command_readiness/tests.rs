use super::*;

#[test]
fn readiness_protocol_is_the_protocol_the_sealed_supervisor_speaks() {
    assert_eq!(
        CommandReadinessRuntime::PROTOCOL.get(),
        sandbox_command_supervisor::protocol::VERSION,
        "a readiness answer must report the protocol its sealed supervisor actually speaks"
    );
}
