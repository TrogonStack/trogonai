//! A worker announces targeted dispatch only when it can authorize the cleanups the broker will send it.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use trogon_sandbox_contract::WorkerDispatchProtocol;
use trogon_sandbox_protocol::{DispatchVerifier, EnforcementMode};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn keyed(mode: EnforcementMode) -> Result<DispatchVerifier, Box<dyn std::error::Error>> {
    let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]).verifying_key();
    Ok(DispatchVerifier::new(mode).with_key("k1", &B64.encode(key.as_bytes()))?)
}

#[test]
fn a_ledger_with_required_signatures_takes_targeted_dispatch() -> TestResult {
    assert_eq!(
        keyed(EnforcementMode::Require)?.dispatch_protocol(true),
        WorkerDispatchProtocol::TargetedV1
    );
    Ok(())
}

#[test]
fn a_ledger_without_required_signatures_stays_on_legacy_dispatch() -> TestResult {
    for mode in [EnforcementMode::Warn, EnforcementMode::Off] {
        assert_eq!(
            keyed(mode)?.dispatch_protocol(true),
            WorkerDispatchProtocol::Legacy,
            "{mode:?}"
        );
    }
    assert_eq!(
        DispatchVerifier::new(EnforcementMode::Require).dispatch_protocol(true),
        WorkerDispatchProtocol::Legacy,
        "required signatures with no key to check them"
    );
    Ok(())
}

#[test]
fn a_worker_without_a_ledger_stays_on_legacy_dispatch() -> TestResult {
    assert_eq!(
        keyed(EnforcementMode::Require)?.dispatch_protocol(false),
        WorkerDispatchProtocol::Legacy
    );
    Ok(())
}
