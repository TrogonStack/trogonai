//! One fresh instance per operation. Neither the caller nor a checkpoint
//! supplies the policy, clock or nonce used to authenticate that operation.
use crate::{plan, registry::verifier, trogon::trial::host_io};
use anyhow::{Context, Result, ensure};
use ed25519_dalek::Signature;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::cell::RefCell;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    project: String,
    agent: String,
    caller: String,
    approver: String,
    artifact: String,
    operations: Vec<String>,
    generation: u64,
    expires: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub request: String,
    caller: String,
    identity: Option<String>,
    approval: Option<String>,
}

struct Lease {
    snapshot: String,
    expires: u64,
}

thread_local! {
    static ACTIVE: RefCell<Option<Lease>> = const { RefCell::new(None) };
}

pub fn check() -> Result<()> {
    ACTIVE.with_borrow(|lease| {
        if let Some(lease) = lease {
            ensure!(
                host_io::policy() == lease.snapshot && host_io::now() < lease.expires,
                "policy withdrawn"
            );
        }
        Ok(())
    })
}

impl Envelope {
    pub fn authorize(&self, agent: &str, artifact: &str, operation: &str) -> Result<()> {
        let snapshot = host_io::policy();
        let policy: Policy = serde_json::from_str(&snapshot)?;
        let now = host_io::now();
        ensure!(
            policy.project == plan::PROJECT
                && policy.generation > 0
                && policy.agent == agent
                && policy.artifact == artifact
                && policy.operations.iter().any(|op| op == operation)
                && policy.expires > now,
            "operation denied"
        );
        let nonce = host_io::challenge();
        ensure!(hex::decode(&nonce)?.len() == 32, "invalid challenge");
        let digest = hex::encode(Sha256::digest(snapshot.as_bytes()));
        let verify = |role: &str, id: &str, proof: &str| -> Result<()> {
            let message = format!(
                "trogon.registry.v1\n{role}\n{nonce}\n{digest}\n{}",
                self.request
            );
            let bytes: [u8; 64] = hex::decode(proof)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid proof"))?;
            verifier(id)?
                .verify_strict(message.as_bytes(), &Signature::from_bytes(&bytes))
                .map_err(|_| anyhow::anyhow!("invalid signature"))?;
            Ok(())
        };
        verify("caller", &policy.caller, &self.caller)?;
        match operation {
            "provision" => verify(
                "identity",
                agent,
                self.identity.as_deref().context("missing identity proof")?,
            )?,
            "activate" => {
                ensure!(
                    policy.approver != policy.caller && policy.approver != agent,
                    "independent approval required"
                );
                verify(
                    "approval",
                    &policy.approver,
                    self.approval.as_deref().context("missing approval")?,
                )?;
            }
            _ => {}
        }
        ACTIVE.with_borrow_mut(|lease| {
            *lease = Some(Lease {
                snapshot,
                expires: policy.expires.min(now.saturating_add(60)),
            })
        });
        check()
    }
}
