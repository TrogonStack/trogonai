use super::*;
use trogon_sandbox_contract::{DispatchAttemptId, DispatchTarget, LeaseEpoch, LeaseId, ProviderKind};

#[test]
fn terminal_receipts_bind_every_field_and_support_overlapping_keys() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("trust.json");
    let worker = WorkerId::new("assigned")?;
    let make = |n| TerminalSigner {
        deployment: "test".to_owned(),
        key: SigningKey::from_bytes(&[n; 32]),
    };
    let (old, new) = (make(1), make(2));
    let public = |s: &TerminalSigner| STANDARD.encode(s.key.verifying_key().to_bytes());
    let load = |deployment: &str, keys: Vec<String>| -> Result<TerminalTrust, ReceiptError> {
        std::fs::write(
            &file,
            serde_json::to_vec(&serde_json::json!({"deployment":deployment,"workers":{"assigned":keys}}))?,
        )?;
        TerminalTrust::load(&file)
    };
    let trust = load("test", vec![public(&old), public(&new)])?;
    let query = TerminalQuery {
        tenant: TenantId::new("tenant")?,
        identity: LeaseAttemptIdentity {
            provider: ProviderKind::DarwinVm,
            lease_id: LeaseId::new("lease"),
            target: DispatchTarget {
                worker_id: worker,
                attempt_id: DispatchAttemptId::new("one")?,
                epoch: Some(LeaseEpoch::FIRST),
            },
        },
    };
    let reason = TerminalReason::CpuExhausted;
    for signer in [&old, &new] {
        assert_eq!(trust.verify(&query, signer.sign(&query, reason)?), Some(reason));
    }
    let mut variants = Vec::new();
    let mut changed = query.clone();
    changed.tenant = TenantId::new("other")?;
    variants.push(changed);
    let mut changed = query.clone();
    changed.identity.lease_id = LeaseId::new("other");
    variants.push(changed);
    let mut changed = query.clone();
    changed.identity.provider = ProviderKind::Mock;
    variants.push(changed);
    let mut changed = query.clone();
    changed.identity.target.worker_id = WorkerId::new("other")?;
    variants.push(changed);
    let mut changed = query.clone();
    changed.identity.target.attempt_id = DispatchAttemptId::new("two")?;
    variants.push(changed);
    let mut changed = query.clone();
    changed.identity.target.epoch = Some(LeaseEpoch::new(2)?);
    variants.push(changed);
    for changed in variants {
        assert!(trust.verify(&changed, old.sign(&query, reason)?).is_none());
    }
    let mut tampered = old.sign(&query, reason)?;
    tampered.reason = TerminalReason::WorkerStopped;
    assert!(trust.verify(&query, tampered).is_none());
    assert!(
        load("different", vec![public(&old)])?
            .verify(&query, old.sign(&query, reason)?)
            .is_none()
    );
    assert!(
        load("test", vec![public(&new)])?
            .verify(&query, old.sign(&query, reason)?)
            .is_none()
    );
    std::fs::write(
        &file,
        serde_json::to_vec(
            &serde_json::json!({"deployment":"test","workers":{"a":[public(&old)],"b":[public(&old)]}}),
        )?,
    )?;
    assert!(TerminalTrust::load(&file).is_err());
    Ok(())
}
