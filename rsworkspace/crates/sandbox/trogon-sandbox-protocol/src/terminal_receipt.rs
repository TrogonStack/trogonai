//! Worker-authenticated evidence of a completed teardown, queried by the owning broker.
use std::collections::{HashMap, HashSet};
use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{LeaseAttemptIdentity, LeaseReleasedReason, TenantId, WorkerId};
use zeroize::Zeroizing;

const PURPOSE: &str = "trogon.sandbox.worker.terminal_receipt.v1";

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct TerminalQuery {
    pub tenant: TenantId,
    pub identity: LeaseAttemptIdentity,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalReason {
    CpuExhausted,
    CpuAccountingLost,
    WorkerStopped,
}

impl TerminalReason {
    pub fn released(self) -> LeaseReleasedReason {
        match self {
            Self::CpuExhausted => LeaseReleasedReason::Expired,
            Self::CpuAccountingLost | Self::WorkerStopped => LeaseReleasedReason::Failed,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct TerminalReceipt {
    pub reason: TerminalReason,
    signature: String,
}

fn message(deployment: &str, query: &TerminalQuery, reason: TerminalReason) -> Result<Vec<u8>, ReceiptError> {
    Ok(serde_json::to_vec(&(PURPOSE, deployment, query, reason))?)
}

#[derive(Debug, thiserror::Error)]
pub enum ReceiptError {
    #[error("cannot read terminal receipt configuration")]
    Io(#[from] std::io::Error),
    #[error("invalid terminal receipt configuration or message")]
    Json(#[from] serde_json::Error),
    #[error("invalid terminal receipt key or deployment identifier")]
    Key,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignerConfig {
    deployment: String,
    seed: String,
}

pub struct TerminalSigner {
    deployment: String,
    key: SigningKey,
}

impl TerminalSigner {
    pub fn load(path: &Path) -> Result<Self, ReceiptError> {
        let bytes = Zeroizing::new(std::fs::read(path)?);
        let config: SignerConfig = serde_json::from_slice(&bytes).map_err(|_| ReceiptError::Key)?;
        let seed = Zeroizing::new(config.seed);
        let bytes = Zeroizing::new(STANDARD.decode(seed.as_bytes()).map_err(|_| ReceiptError::Key)?);
        if config.deployment.trim().is_empty() {
            return Err(ReceiptError::Key);
        }
        let key = SigningKey::from_bytes(bytes.as_slice().try_into().map_err(|_| ReceiptError::Key)?);
        Ok(Self {
            deployment: config.deployment,
            key,
        })
    }

    pub fn sign(&self, query: &TerminalQuery, reason: TerminalReason) -> Result<TerminalReceipt, ReceiptError> {
        let signature = self.key.sign(&message(&self.deployment, query, reason)?);
        Ok(TerminalReceipt {
            reason,
            signature: STANDARD.encode(signature.to_bytes()),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustConfig {
    deployment: String,
    workers: HashMap<WorkerId, Vec<String>>,
}

pub struct TerminalTrust {
    deployment: String,
    workers: HashMap<WorkerId, Vec<VerifyingKey>>,
}

impl TerminalTrust {
    pub fn load(path: &Path) -> Result<Self, ReceiptError> {
        let config: TrustConfig = serde_json::from_slice(&std::fs::read(path)?)?;
        if config.deployment.trim().is_empty() {
            return Err(ReceiptError::Key);
        }
        let mut workers = HashMap::new();
        let mut used = HashSet::new();
        for (worker, encoded) in config.workers {
            if encoded.is_empty() || encoded.len() > 4 {
                return Err(ReceiptError::Key);
            }
            let mut keys = Vec::new();
            for value in encoded {
                let raw: [u8; 32] = STANDARD
                    .decode(value)
                    .ok()
                    .and_then(|bytes| bytes.try_into().ok())
                    .ok_or(ReceiptError::Key)?;
                let key = VerifyingKey::from_bytes(&raw).map_err(|_| ReceiptError::Key)?;
                if key.is_weak() || !used.insert(raw) {
                    return Err(ReceiptError::Key);
                }
                keys.push(key);
            }
            workers.insert(worker, keys);
        }
        Ok(Self {
            deployment: config.deployment,
            workers,
        })
    }

    pub fn enrolled(&self, worker: &WorkerId) -> bool {
        self.workers.contains_key(worker)
    }

    pub fn verify(&self, query: &TerminalQuery, receipt: TerminalReceipt) -> Option<TerminalReason> {
        let keys = self.workers.get(&query.identity.target.worker_id)?;
        let message = message(&self.deployment, query, receipt.reason).ok()?;
        let signature = Signature::from_slice(&STANDARD.decode(receipt.signature).ok()?).ok()?;
        keys.iter()
            .any(|key| key.verify_strict(&message, &signature).is_ok())
            .then_some(receipt.reason)
    }
}

#[cfg(test)]
mod tests {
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
}
