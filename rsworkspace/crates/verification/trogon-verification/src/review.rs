//! Detached signatures for decisions submitted over a reviewer's own broker grant.
use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};
use async_nats::Client;
use futures_util::StreamExt;
use prost::Message;
use serde::{Deserialize, Serialize};
use ssh_key::{Algorithm, PublicKey, SshSig};

use crate::{
    Journal, Principal, Project, Service, edge,
    jetstream::{Evidence, JetStreamJournal},
    valid_token,
    wire::{Command, CommandReply, Decision, ObjectPin, Receipt, command_reply},
};

const NAMESPACE: &str = "trogon-verification-review-v1";
const SIGNATURE_LIMIT: u64 = 4096;

pub(crate) fn public_key(bytes: &[u8]) -> Result<PublicKey> {
    let text = std::str::from_utf8(bytes)?.trim_end();
    ensure!(
        text.len() <= 8192 && !text.contains(['\r', '\n']),
        "expected one SSH public key"
    );
    let key = PublicKey::from_openssh(text)?;
    ensure!(key.algorithm() == Algorithm::Ed25519, "expected Ed25519 review key");
    Ok(key)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    incarnation: String,
    policy: String,
    head: u64,
    actor: String,
    role: String,
    command: Command,
}

impl Request {
    pub(crate) fn new(
        store: &JetStreamJournal,
        policy: &str,
        head: u64,
        actor: &str,
        role: &str,
        command: Command,
    ) -> Self {
        Self {
            incarnation: store.incarnation(),
            policy: policy.into(),
            head,
            actor: actor.into(),
            role: role.into(),
            command,
        }
    }

    pub(crate) fn document(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    fn check(&self, key: &PublicKey, signature: &[u8]) -> Result<()> {
        ensure!(signature.len() <= SIGNATURE_LIMIT as usize, "oversized signature");
        key.verify(NAMESPACE, self.document()?.as_bytes(), &SshSig::from_pem(signature)?)?;
        Ok(())
    }

    pub(crate) async fn recover(self, store: &JetStreamJournal, key: &PublicKey, prior: &Decision) -> Result<Command> {
        let pin = prior.pins.last().context("missing reviewer signature")?;
        ensure!(
            pin.length <= SIGNATURE_LIMIT && prior.pins.len() == self.command.pins.len() + 1,
            "invalid approval pins"
        );
        let signature = store
            .retrieve(
                &self.command.project,
                &Evidence {
                    generation: pin.generation.clone(),
                    digest: pin.digest.clone(),
                    length: pin.length,
                },
            )
            .await?;
        self.check(key, &signature)?;
        Ok(self.authorized(pin.clone()))
    }

    fn authorized(mut self, pin: ObjectPin) -> Command {
        self.command.pins.push(pin);
        self.command
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Signed {
    request: Request,
    signature: String,
}

pub async fn submit(client: &Client, project: &str, grant: &str, file: &Path, signature: &Path) -> Result<Receipt> {
    ensure!(
        fs::metadata(file)?.len() <= 256 * 1024 && fs::metadata(signature)?.len() <= SIGNATURE_LIMIT,
        "invalid review size"
    );
    let document = fs::read_to_string(file)?;
    let request: Request = serde_json::from_str(&document)?;
    ensure!(
        request.document()? == document && request.command.project == project,
        "wrong or noncanonical review"
    );
    let id = request.command.id.clone();
    let signed = Signed {
        request,
        signature: fs::read_to_string(signature)?,
    };
    edge::exchange(
        client,
        edge::subject(project, grant)?,
        serde_json::to_vec(&signed)?,
        &id,
    )
    .await
}

async fn accept(store: &JetStreamJournal, principal: Principal<'_>, key: &PublicKey, bytes: &[u8]) -> Result<Receipt> {
    ensure!(bytes.len() <= 256 * 1024, "oversized review");
    let Signed { request, signature } = serde_json::from_slice(bytes)?;
    ensure!(
        request.incarnation == store.incarnation()
            && request.role == principal.role
            && request.actor == principal.actor,
        "different grant or journal"
    );
    principal.admit(&request.command)?;
    request.check(key, signature.as_bytes())?;
    let records = store.read(principal.project).await?;
    let project = Project::replay(principal.project, &records)?;
    ensure!(
        project.policy == request.policy && !project.policy.is_empty(),
        "unregistered or changed policy"
    );
    let service = Service::new(store.clone());
    let head = request.head;
    if project.head != head {
        for record in records {
            let prior = Decision::decode(record.bytes.as_slice())?;
            if prior.id == request.command.id && prior.previous_sequence == head {
                let command = request.recover(store, key, &prior).await?;
                return service.submit_at(principal, &command, Some(head)).await;
            }
        }
        anyhow::bail!("stale approval");
    }
    let pin = store.stage(principal.project, signature.as_bytes()).await?;
    service
        .submit_at(principal, &request.authorized(pin.into()), Some(head))
        .await
}

pub async fn serve(
    client: &Client,
    store: &JetStreamJournal,
    principal: Principal<'_>,
    grant: &str,
    path: &Path,
) -> Result<()> {
    ensure!(
        valid_token(principal.actor)
            && matches!(
                principal.role,
                "reviewer" | "verifier" | "design-reviewer" | "code-reviewer" | "release-owner" | "publisher"
            ),
        "invalid review grant"
    );
    let key = public_key(&fs::read(path)?)?;
    let address = edge::subject(principal.project, grant)?;
    let mut inbox = client
        .queue_subscribe(address.clone(), "verification-writers".into())
        .await?;
    client.flush().await?;
    while let Some(message) = inbox.next().await {
        let Some(reply) = message.reply else { continue };
        if message.subject.as_str() != address || !reply.as_str().starts_with("_INBOX.") {
            continue;
        }
        let result = match accept(store, principal, &key, &message.payload).await {
            Ok(receipt) => command_reply::Result::Receipt(receipt),
            Err(_) => command_reply::Result::Error(
                "No confirmed review. Check signature, grant, policy and journal position.".into(),
            ),
        };
        client
            .publish(reply, CommandReply { result: Some(result) }.encode_to_vec().into())
            .await?;
    }
    anyhow::bail!("review subscription ended")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        now,
        wire::{
            AdmitClaim, ProofCommand, ProofRequirement, ProposeClaim, RegisterProject, command::Action,
            proof_command::Action as Proof,
        },
    };
    use ssh_key::{HashAlg, LineEnding, PrivateKey, private::Ed25519Keypair};
    use trogon_nats::test_support::JetStreamTestServer;

    pub(crate) fn signing_key() -> Result<PrivateKey> {
        let mut bytes = [0u8; 32];
        for half in bytes.as_chunks_mut::<16>().0 {
            half.copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        }
        Ok(PrivateKey::new(Ed25519Keypair::from_seed(&bytes).into(), "")?)
    }

    fn sign(request: &Request, key: &PrivateKey) -> Result<Vec<u8>> {
        let document = request.document()?;
        let signature = key
            .sign(NAMESPACE, HashAlg::Sha512, document.as_bytes())?
            .to_pem(LineEnding::LF)?;
        Ok(serde_json::to_vec(&Signed {
            request: serde_json::from_str(&document)?,
            signature,
        })?)
    }

    pub(crate) async fn approve(
        store: &JetStreamJournal,
        principal: Principal<'_>,
        key: &PrivateKey,
        document: &str,
    ) -> Result<Receipt> {
        let signed = sign(&serde_json::from_str(document)?, key)?;
        accept(store, principal, key.public_key(), &signed).await
    }

    #[tokio::test]
    async fn independent_signature_is_bound_to_grant_journal_and_decision() -> Result<()> {
        let server = JetStreamTestServer::start().await;
        let store = JetStreamJournal::open(server.client().await, 1).await?;
        let service = Service::new(store.clone());
        let project = "candidate";
        let policy = "separate";
        let principal = Principal {
            project,
            actor: "judge",
            role: "reviewer",
        };
        let command = |id: &str, key: &str, action: Action, version| -> Result<Command> {
            Ok(Command {
                project: project.into(),
                kind: crate::owner(&action)?.0.into(),
                key: key.into(),
                id: id.into(),
                cause: "request".into(),
                correlation: "design".into(),
                action: Some(action),
                expected_version: version,
                pins: vec![],
            })
        };
        let register = command(
            "register",
            "scope",
            Action::RegisterProject(RegisterProject {
                name: project.into(),
                source_scope: "scheduler".into(),
                policy: policy.into(),
            }),
            0,
        )?;
        let proof = |action| {
            Action::Proof(ProofCommand {
                revision: 1,
                action: Some(action),
            })
        };
        let propose = command(
            "propose",
            "design",
            proof(Proof::ProposeClaim(ProposeClaim {
                manifest: "source".into(),
                domain: "schedules".into(),
                objective: "removal".into(),
                requirements: vec![ProofRequirement {
                    obligation: "removal".into(),
                    task: "test-task".into(),
                    package: "test-package".into(),
                    method: "lean".into(),
                    inventory: vec!["law".into()],
                    controls: vec!["mutant".into()],
                    slots: vec!["primary".into()],
                    allocation: 1,
                    ambiguous: false,
                }],
            })),
            0,
        )?;
        for cmd in [register, propose] {
            let role = crate::owner(cmd.action.as_ref().context("action")?)?.1;
            assert!(
                service
                    .submit(
                        Principal {
                            project,
                            actor: "operator",
                            role
                        },
                        &cmd
                    )
                    .await?
                    .refusal
                    .is_empty()
            );
        }
        let admit = command(
            "admit",
            "design",
            proof(Proof::AdmitClaim(AdmitClaim {
                manifest: "source".into(),
                policy: policy.into(),
                allowance: 1,
                attempts: 1,
                rounds: 1,
                deadline: now()? + 600,
                rationale: "one inspection".into(),
            })),
            1,
        )?;
        let key = signing_key()?;
        let other = signing_key()?;
        let head = store.project_head(project).await?;
        let mut request = Request::new(&store, policy, head, principal.actor, principal.role, admit);
        let signed = sign(&request, &key)?;
        assert!(accept(&store, principal, other.public_key(), &signed).await.is_err());
        assert!(
            accept(
                &store,
                Principal {
                    actor: "other",
                    ..principal
                },
                key.public_key(),
                &signed
            )
            .await
            .is_err()
        );
        let mut altered: Signed = serde_json::from_slice(&signed)?;
        altered.request.command.id = "changed".into();
        assert!(
            accept(&store, principal, key.public_key(), &serde_json::to_vec(&altered)?)
                .await
                .is_err()
        );
        request.incarnation = "replaced".into();
        assert!(
            accept(&store, principal, key.public_key(), &sign(&request, &key)?)
                .await
                .is_err()
        );
        request.incarnation = store.incarnation();
        request.head = 0;
        assert!(
            accept(&store, principal, key.public_key(), &sign(&request, &key)?)
                .await
                .is_err()
        );
        assert_eq!(store.project_head(project).await?, head);
        let confirmed = accept(&store, principal, key.public_key(), &signed).await?;
        assert!(confirmed.refusal.is_empty(), "{}", confirmed.refusal);
        assert_eq!(confirmed, accept(&store, principal, key.public_key(), &signed).await?);
        assert_eq!(store.read(project).await?.len(), 3);
        Ok(())
    }
}
