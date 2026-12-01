//! Worker-authenticated evidence of a completed teardown, queried by the owning broker.
use std::collections::{HashMap, HashSet};
use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{LeaseAttemptIdentity, LeaseReleasedReason, TenantId, WorkerId};
use zeroize::Zeroizing;

use crate::constants::TERMINAL_RECEIPT_PURPOSE as PURPOSE;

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
mod tests;
