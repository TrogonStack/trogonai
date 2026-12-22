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

mod constants;
use constants::{NAMESPACE, SIGNATURE_LIMIT};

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
pub(crate) mod tests;
