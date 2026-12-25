use crate::{
    AppendError, Journal, Principal, Project,
    jetstream::{Evidence, JetStreamJournal},
    project::subject,
    valid_token,
    wire::{Command, ObjectPin, Receipt, command::Action},
};
use anyhow::{Context as _, Result, bail, ensure};
use prost::Message;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

#[allow(async_fn_in_trait)]
pub trait Repository: Journal {
    async fn verify_pin(&self, project: &str, pin: &ObjectPin) -> Result<()>;
}

impl From<Evidence> for ObjectPin {
    fn from(value: Evidence) -> Self {
        Self {
            generation: value.generation,
            digest: value.digest,
            length: value.length,
        }
    }
}

impl Repository for JetStreamJournal {
    async fn verify_pin(&self, project: &str, pin: &ObjectPin) -> Result<()> {
        self.retrieve(
            project,
            &Evidence {
                generation: pin.generation.clone(),
                digest: pin.digest.clone(),
                length: pin.length,
            },
        )
        .await?;
        Ok(())
    }
}

pub fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

pub struct Service<J> {
    store: J,
    clock: fn() -> Result<u64>,
}

impl<J: Repository> Service<J> {
    pub fn new(store: J) -> Self {
        Self::with_clock(store, now)
    }
    pub fn with_clock(store: J, clock: fn() -> Result<u64>) -> Self {
        Self { store, clock }
    }

    pub async fn load(&self, project: &str) -> Result<Project> {
        ensure!(valid_token(project), "invalid project");
        Project::replay(project, &self.store.read(project).await?)
    }

    pub async fn submit(&self, principal: Principal<'_>, command: &Command) -> Result<Receipt> {
        self.submit_at(principal, command, None).await
    }

    pub(crate) async fn submit_at(
        &self,
        principal: Principal<'_>,
        command: &Command,
        head: Option<u64>,
    ) -> Result<Receipt> {
        let intent = principal.admit(command)?;
        for _ in 0..8 {
            let mut state = self.load(principal.project).await?;
            if let Some(receipt) = state.lookup(&command.id, &intent)? {
                return Ok(receipt);
            }
            ensure!(
                head.is_none_or(|sequence| sequence == state.head),
                "reviewed project has changed"
            );
            for pin in &command.pins {
                self.store.verify_pin(principal.project, pin).await?;
            }
            if let Some(Action::RetireObject(p)) = &command.action {
                self.store
                    .verify_pin(
                        principal.project,
                        p.object.as_ref().context("missing retirement subject")?,
                    )
                    .await?;
            }
            let decision = state.prepare(principal, command, intent.clone(), (self.clock)()?)?;
            let (kind, key) = subject(&decision);
            let mut receipt = state.apply(&decision, 0)?;
            let bytes = decision.encode_to_vec();
            ensure!(bytes.len() <= 512 * 1024, "decision too large");
            match self.store.append(principal.project, kind, key, state.head, bytes).await {
                Ok(sequence) if sequence > state.head => {
                    receipt.sequence = sequence;
                    return Ok(receipt);
                }
                Err(AppendError::Conflict) => continue,
                Err(AppendError::Unavailable(reason)) => return Err(AppendError::Unavailable(reason).into()),
                Ok(_) | Err(AppendError::Unknown(_)) => {
                    if let Ok(fresh) = self.load(principal.project).await
                        && let Some(result) = fresh.lookup(&command.id, &intent)?
                    {
                        return Ok(result);
                    }
                    return Err(AppendError::Unknown(command.id.clone()).into());
                }
            }
        }
        bail!("project contention, retry with original command ID")
    }

    /// Live processors use fresh authority. Rebuilding views never calls this method.
    pub async fn process(&self, project: &str, limit: usize) -> Result<Vec<Receipt>> {
        ensure!((1..=256).contains(&limit), "invalid processor limit");
        let mut results = Vec::new();
        for _ in 0..limit {
            let state = self.load(project).await?;
            let Some(pending) = state
                .proofs
                .pending((self.clock)()?, &state.restrictions(), &state.policy)
                .into_iter()
                .next()
            else {
                break;
            };
            let mut cmd = Command {
                project: project.into(),
                kind: pending.kind.into(),
                key: pending.key.clone(),
                expected_version: state.version(pending.kind, &pending.key),
                correlation: pending.key,
                cause: "work-scan".into(),
                action: Some(Action::Proof(pending.command)),
                ..Default::default()
            };
            cmd.id = format!("auto-{}", hex::encode(Sha256::digest(cmd.encode_to_vec())));
            let receipt = self
                .submit(
                    Principal {
                        project,
                        actor: pending.role,
                        role: pending.role,
                    },
                    &cmd,
                )
                .await?;
            let refused = !receipt.refusal.is_empty();
            results.push(receipt);
            if refused {
                break;
            }
        }
        Ok(results)
    }
}
