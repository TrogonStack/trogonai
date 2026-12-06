use super::{Request, Store};
use crate::access::{AccessError, Caller};
use anyhow::{Context, Result, ensure};
use async_nats::jetstream::kv;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{ChannelPath, Permission},
    issue::{Issue, IssueError},
    issue_form::{IssueForm, Submission, valid_id},
};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_decider_nats::ensure_bucket;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Head {
    revision: u64,
    channel: ChannelPath,
    form: Option<IssueForm>,
}

fn head_key(board: &str, id: &str) -> Result<String> {
    crate::board_id(board)?;
    ensure!(valid_id(id), IssueError::Invalid("form ID"));
    Ok(format!("head.{board}.{id}"))
}
fn archived_key(board: &str, id: &str, rev: u64) -> String {
    format!("archive.{board}.{id}.{rev}")
}

impl Store {
    async fn form_bucket(&self) -> Result<kv::Store> {
        Ok(ensure_bucket(
            &self.js,
            kv::Config {
                bucket: "board-issue-forms".into(),
                history: 1,
                ..Default::default()
            },
        )
        .await?)
    }

    async fn form_management(&self, board: &str, caller: &Caller) -> Result<()> {
        let grants = self.board_state(board).await?.resolve_board(&caller.access);
        ensure!(
            grants.permissions.contains(&Permission::Manage) && grants.permissions.contains(&Permission::Read),
            AccessError::Denied
        );
        Ok(())
    }

    pub async fn save_issue_form(
        &self,
        board: &str,
        caller: &Caller,
        expected: u64,
        form: IssueForm,
    ) -> Result<IssueForm> {
        self.form_management(board, caller).await?;
        form.validate()?;
        for element in &form.elements {
            if let board_domain::issue_form::FormElement::Question(question) = element
                && let Some(board_domain::issue_form::Answer::Artifacts(artifacts)) = &question.default
            {
                for artifact in artifacts {
                    self.check_form_artifact(board, caller, &form.channel, artifact).await?;
                }
            }
        }
        ensure!(
            self.channel_access(board, &caller.access, &form.channel)
                .await?
                .permissions
                .contains(&Permission::Read),
            AccessError::Denied
        );
        let id = form.id.clone();
        let head = self.change_form_head(board, &id, expected, Some(form)).await?;
        head.form.context("saved form descriptor missing")
    }
    pub async fn delete_issue_form(&self, board: &str, caller: &Caller, id: &str, expected: u64) -> Result<u64> {
        self.form_management(board, caller).await?;
        self.get_issue_form(board, caller, id).await?;
        Ok(self.change_form_head(board, id, expected, None).await?.revision)
    }

    async fn change_form_head(
        &self,
        board: &str,
        id: &str,
        expected: u64,
        mut form: Option<IssueForm>,
    ) -> Result<Head> {
        let key = head_key(board, id)?;
        let kv = self.form_bucket().await?;
        let current = kv.entry(&key).await?;
        let previous = current
            .as_ref()
            .map(|entry| serde_json::from_slice::<Head>(&entry.value))
            .transpose()?;
        ensure!(
            previous.as_ref().map_or(0, |p| p.revision) == expected,
            IssueError::RevisionConflict
        );
        let channel = match (&previous, &form) {
            (Some(old), Some(new)) if old.channel != new.channel => {
                return Err(IssueError::Invalid("form channel is immutable").into());
            }
            (Some(old), None) if old.form.is_none() => return Err(IssueError::Missing.into()),
            (Some(old), _) => old.channel.clone(),
            (None, Some(new)) => new.channel.clone(),
            (None, None) => return Err(IssueError::Missing.into()),
        };
        let revision = expected.checked_add(1).context("form revision overflow")?;
        if let Some(new) = &mut form {
            new.revision = revision;
        }
        let head = Head {
            channel,
            form,
            revision,
        };
        if let Some(entry) = &current {
            // Archive only the value that won its CAS. A crash before the head update is harmless.
            match kv.create(archived_key(board, id, expected), entry.value.clone()).await {
                Ok(_) => {}
                Err(e) if e.kind() == kv::CreateErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        match kv
            .update(
                key,
                serde_json::to_vec(&head)?.into(),
                current.map_or(0, |e| e.revision),
            )
            .await
        {
            Ok(_) => Ok(head),
            Err(e) if e.kind() == kv::UpdateErrorKind::WrongLastRevision => Err(IssueError::RevisionConflict.into()),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn list_issue_forms(&self, board: &str, caller: &Caller) -> Result<Vec<IssueForm>> {
        crate::board_id(board)?;
        let kv = self.form_bucket().await?;
        let grants = self.board_state(board).await?;
        let mut forms = Vec::new();
        let mut keys = kv.keys().await?;
        let prefix = format!("head.{board}.");
        while let Some(key) = keys.try_next().await? {
            if !key.starts_with(&prefix) {
                continue;
            }
            if let Some(bytes) = kv.get(&key).await? {
                let head: Head = serde_json::from_slice(&bytes)?;
                if grants
                    .resolve(&caller.access, &head.channel)
                    .permissions
                    .contains(&Permission::Read)
                    && let Some(form) = head.form
                {
                    forms.push(form);
                }
            }
        }
        forms.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(forms)
    }
    pub async fn get_issue_form(&self, board: &str, caller: &Caller, id: &str) -> Result<IssueForm> {
        let key = head_key(board, id)?;
        let bytes = self.form_bucket().await?.get(key).await?.ok_or(IssueError::Missing)?;
        let head: Head = serde_json::from_slice(&bytes)?;
        ensure!(
            self.channel_access(board, &caller.access, &head.channel)
                .await?
                .permissions
                .contains(&Permission::Read),
            IssueError::Missing
        );
        Ok(head.form.ok_or(IssueError::Missing)?)
    }

    async fn check_form_artifact(
        &self,
        board: &str,
        caller: &Caller,
        channel: &ChannelPath,
        artifact: &board_domain::issue_form::ArtifactReference,
    ) -> Result<()> {
        let issue = Box::pin(self.get_issue(board, caller, &artifact.issue_id)).await?;
        ensure!(
            &issue.data.channel == channel,
            IssueError::Invalid("artifact belongs to a different channel")
        );
        Box::pin(self.get_issue_artifact(board, caller, &issue.id, artifact.number)).await?;
        Ok(())
    }
    pub async fn submit_issue_form(
        &self,
        board: &str,
        caller: &Caller,
        submission: Submission,
        key: Option<&str>,
    ) -> Result<Issue> {
        self.submit_issue_form_checked(board, caller, submission, key, async |_, _| {
            Ok(std::collections::BTreeSet::new())
        })
        .await
    }
    pub async fn submit_issue_form_checked<F, Fut>(
        &self,
        board: &str,
        caller: &Caller,
        submission: Submission,
        key: Option<&str>,
        eligible: F,
    ) -> Result<Issue>
    where
        F: Fn(ChannelPath, std::collections::BTreeSet<String>) -> Fut,
        Fut: std::future::Future<Output = Result<std::collections::BTreeSet<String>>> + Send,
    {
        let current_key = head_key(board, &submission.form_id)?;
        ensure!(
            key.is_none_or(|k| !k.trim().is_empty() && k.len() <= 512),
            IssueError::Invalid("idempotency key")
        );
        let kv = self.form_bucket().await?;
        let current: Head = serde_json::from_slice(&kv.get(current_key).await?.ok_or(IssueError::Missing)?)?;
        let rights = self
            .channel_access(board, &caller.access, &current.channel)
            .await?
            .permissions;
        ensure!(
            rights.contains(&Permission::Read) && rights.contains(&Permission::Post),
            AccessError::Denied
        );
        submission.validate_uploads()?;
        let fingerprint: [u8; 32] = Sha256::digest(serde_json::to_vec(&submission)?).into();
        let digest = fingerprint.to_vec();
        let slot = key
            .map(|k| serde_json::to_vec(&(board, caller.actor(), k)))
            .transpose()?
            .map(|v| format!("submission.{}", URL_SAFE_NO_PAD.encode(Sha256::digest(v))));
        let prior = if let Some(slot) = &slot {
            kv.get(slot).await?
        } else {
            None
        };
        if let Some(prior) = &prior {
            ensure!(prior.as_ref() == digest, IssueError::KeyConflict);
        }
        let form = if current.revision == submission.revision {
            current.form.ok_or(IssueError::Missing)?
        } else {
            ensure!(prior.is_some(), IssueError::RevisionConflict);
            let bytes = kv
                .get(archived_key(board, &submission.form_id, submission.revision))
                .await?
                .context("submitted form version is missing")?;
            serde_json::from_slice::<Head>(&bytes)?
                .form
                .ok_or(IssueError::Missing)?
        };
        let mut rendered = form.render(board, &submission)?;
        let issue_key = slot.as_ref().map(|s| format!("board.form.{s}"));
        let committed = if prior.is_some() {
            let book = self.issue_book(board).await?;
            book.receipts
                .get(&caller.actor())
                .is_some_and(|keys| issue_key.as_ref().is_some_and(|k| keys.contains_key(k)))
        } else {
            false
        };
        if !committed {
            if !rendered.issue.assignees.is_empty() {
                let workloads = eligible(rendered.issue.channel.clone(), rendered.issue.assignees.clone()).await?;
                rendered.issue.status.on_assignment(!workloads.is_empty());
            }
            for artifact in &rendered.artifacts {
                self.check_form_artifact(board, caller, &form.channel, artifact).await?;
            }
        }
        if prior.is_none()
            && let Some(slot) = slot
        {
            match kv.create(&slot, digest.clone().into()).await {
                Ok(_) => {}
                Err(e) if e.kind() == kv::CreateErrorKind::AlreadyExists => {
                    ensure!(
                        kv.get(slot).await?.is_some_and(|bytes| bytes.as_ref() == digest),
                        IssueError::KeyConflict
                    );
                }
                Err(e) => return Err(e.into()),
            }
        }
        Box::pin(self.mutate_issue(
            board,
            caller,
            Request::CreateForm {
                data: rendered.issue,
                digest: fingerprint,
                uploads: rendered.uploads,
                origin: board.into(),
            },
            issue_key.as_deref(),
        ))
        .await
    }
}
