use super::{Request, Store};
use crate::{
    Family,
    access::{AccessError, Caller},
    legacy_bucket,
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{ChannelPath, Permission},
    issue::{Issue, IssueError},
    issue_form::{
        IssueForm, Submission,
        aggregate::{DeleteIssueForm, FORM_ALREADY_IMPORTED, ImportIssueForm, IssueFormState, SaveIssueForm},
        valid_id,
    },
};
use futures_util::TryStreamExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use trogon_decider::Decider;
use trogon_decider_runtime::{CommandError, ConflictRetryLimit};
use trogonai_proto::board::forms::v1;

/// Retired KV bucket that held forms before the form stream. Read only for one-time backfill.
const LEGACY_BUCKET: &str = "board-issue-forms";

/// Legacy KV record shape, decoded only to import it into the form stream.
#[derive(Deserialize)]
struct LegacyHead {
    revision: u64,
    channel: ChannelPath,
    form: Option<IssueForm>,
}

fn form_id(board: &str, id: &str) -> Result<()> {
    crate::board_id(board)?;
    ensure!(valid_id(id), IssueError::Invalid("form ID"));
    Ok(())
}

impl Store {
    async fn form_management(&self, board: &str, caller: &Caller) -> Result<()> {
        let grants = self.board_state(board).await?.resolve_board(&caller.access);
        ensure!(
            grants.permissions.contains(&Permission::Manage) && grants.permissions.contains(&Permission::Read),
            AccessError::Denied
        );
        Ok(())
    }

    /// Runs one command against a single form stream and returns the resulting state.
    async fn form_command<C>(&self, board: &str, command: &C) -> Result<IssueFormState>
    where
        C: Decider<StreamId = str, State = IssueFormState, Event = v1::IssueFormEvent, DecideError = IssueError> + Sync,
    {
        let adapter = self.aggregate(board, Family::IssueForm)?;
        let snapshots = self.family_snapshot(board, Family::IssueForm);
        let result = Box::pin(
            snapshots
                .command(&adapter, command)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute(),
        )
        .await;
        match result {
            Ok(out) => Ok(out.state),
            Err(CommandError::Decide(error)) | Err(CommandError::Evolve(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    /// Rebuilds one form from its stream, importing the legacy record once when the stream is empty.
    async fn form_state(&self, board: &str, id: &str) -> Result<IssueFormState> {
        form_id(board, id)?;
        let state = self
            .state::<IssueFormState, v1::IssueFormEvent>(board, Family::IssueForm, id)
            .await?;
        if state.revision() != 0 {
            return Ok(state);
        }
        let Some(import) = self.legacy_form(board, id).await? else {
            return Ok(state);
        };
        match self.form_command(board, &import).await {
            Ok(state) => Ok(state),
            Err(error)
                if error
                    .downcast_ref::<IssueError>()
                    .is_some_and(|e| *e == IssueError::Invalid(FORM_ALREADY_IMPORTED)) =>
            {
                self.state::<IssueFormState, v1::IssueFormEvent>(board, Family::IssueForm, id)
                    .await
            }
            Err(error) => Err(error),
        }
    }

    async fn legacy_form(&self, board: &str, id: &str) -> Result<Option<ImportIssueForm>> {
        let Some(kv) = legacy_bucket::open(&self.js, LEGACY_BUCKET).await? else {
            return Ok(None);
        };
        let Some(bytes) = kv.get(format!("head.{board}.{id}")).await? else {
            return Ok(None);
        };
        let head: LegacyHead = serde_json::from_slice(&bytes)?;
        let mut archived = Vec::new();
        for revision in 1..head.revision {
            // Each archive entry is the head that a later write replaced.
            let Some(bytes) = kv.get(format!("archive.{board}.{id}.{revision}")).await? else {
                continue;
            };
            let old: LegacyHead = serde_json::from_slice(&bytes)?;
            if let Some(form) = old.form
                && form.revision == revision
                && form.id == id
                && form.channel == head.channel
            {
                archived.push(form);
            }
        }
        Ok(Some(ImportIssueForm {
            id: id.to_owned(),
            revision: head.revision,
            channel: head.channel,
            form: head.form,
            archived,
        }))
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
        form_id(board, &form.id)?;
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
        // Import any legacy record first so the expected revision is checked against it.
        self.form_state(board, &form.id).await?;
        let state = self.form_command(board, &SaveIssueForm { expected, form }).await?;
        state.form().cloned().context("saved form descriptor missing")
    }
    pub async fn delete_issue_form(&self, board: &str, caller: &Caller, id: &str, expected: u64) -> Result<u64> {
        self.form_management(board, caller).await?;
        self.get_issue_form(board, caller, id).await?;
        let state = self
            .form_command(
                board,
                &DeleteIssueForm {
                    id: id.to_owned(),
                    expected,
                },
            )
            .await?;
        Ok(state.revision())
    }

    pub async fn list_issue_forms(&self, board: &str, caller: &Caller) -> Result<Vec<IssueForm>> {
        crate::board_id(board)?;
        let grants = self.board_state(board).await?;
        let mut ids = BTreeSet::new();
        let prefix = format!("trogonai.board.v1.events.{board}.issue_form.");
        let mut subjects = self.stream.info_with_subjects(format!("{prefix}*")).await?;
        while let Some((subject, _)) = subjects.try_next().await? {
            if let Some(id) = subject.strip_prefix(&prefix) {
                ids.insert(id.to_owned());
            }
        }
        if let Some(kv) = legacy_bucket::open(&self.js, LEGACY_BUCKET).await? {
            let legacy = format!("head.{board}.");
            let mut keys = kv.keys().await?;
            while let Some(key) = keys.try_next().await? {
                if let Some(id) = key.strip_prefix(&legacy) {
                    ids.insert(id.to_owned());
                }
            }
        }
        let mut forms = Vec::new();
        for id in ids.iter().filter(|id| valid_id(id)) {
            let state = self.form_state(board, id).await?;
            if let (Some(channel), Some(form)) = (state.channel(), state.form())
                && grants
                    .resolve(&caller.access, channel)
                    .permissions
                    .contains(&Permission::Read)
            {
                forms.push(form.clone());
            }
        }
        Ok(forms)
    }
    pub async fn get_issue_form(&self, board: &str, caller: &Caller, id: &str) -> Result<IssueForm> {
        let state = self.form_state(board, id).await?;
        let channel = state.channel().ok_or(IssueError::Missing)?;
        ensure!(
            self.channel_access(board, &caller.access, channel)
                .await?
                .permissions
                .contains(&Permission::Read),
            IssueError::Missing
        );
        Ok(state.form().cloned().ok_or(IssueError::Missing)?)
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
        self.submit_issue_form_checked(board, caller, submission, key, async |_, _| Ok(BTreeSet::new()))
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
        F: Fn(ChannelPath, BTreeSet<String>) -> Fut,
        Fut: std::future::Future<Output = Result<BTreeSet<String>>> + Send,
    {
        form_id(board, &submission.form_id)?;
        ensure!(
            key.is_none_or(|k| !k.trim().is_empty() && k.len() <= 512),
            IssueError::Invalid("idempotency key")
        );
        let current = self.form_state(board, &submission.form_id).await?;
        let channel = current.channel().ok_or(IssueError::Missing)?;
        let rights = self.channel_access(board, &caller.access, channel).await?.permissions;
        ensure!(
            rights.contains(&Permission::Read) && rights.contains(&Permission::Post),
            AccessError::Denied
        );
        submission.validate_uploads()?;
        let fingerprint: [u8; 32] = Sha256::digest(serde_json::to_vec(&submission)?).into();
        // The issue ledger receipt under this key is the only submission record.
        let issue_key = key
            .map(|k| serde_json::to_vec(&(board, caller.actor(), k)))
            .transpose()?
            .map(|v| format!("board.form.submission.{}", URL_SAFE_NO_PAD.encode(Sha256::digest(v))));
        let committed = if let Some(issue_key) = &issue_key {
            let book = self.issue_book(board).await?;
            book.receipts
                .get(&caller.actor())
                .and_then(|keys| keys.get(issue_key))
                .map(|applied| applied.fingerprint)
        } else {
            None
        };
        if let Some(prior) = committed {
            ensure!(prior == fingerprint, IssueError::KeyConflict);
        }
        let form = if committed.is_some() {
            current
                .form_at(submission.revision)
                .cloned()
                .context("submitted form version is missing")?
        } else {
            ensure!(current.revision() == submission.revision, IssueError::RevisionConflict);
            current.form().cloned().ok_or(IssueError::Missing)?
        };
        let mut rendered = form.render(board, &submission)?;
        if committed.is_none() {
            if !rendered.issue.assignees.is_empty() {
                let workloads = eligible(rendered.issue.channel.clone(), rendered.issue.assignees.clone()).await?;
                rendered.issue.status.on_assignment(!workloads.is_empty());
            }
            for artifact in &rendered.artifacts {
                self.check_form_artifact(board, caller, &form.channel, artifact).await?;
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
