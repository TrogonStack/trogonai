use super::{Request, Store, triage};
use crate::{
    Family,
    access::{AccessError, Caller},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{ChannelPath, Permission},
    issue::{Issue, IssueError},
    issue_form::{
        IssueForm, Submission,
        aggregate::{DeleteIssueForm, IssueFormState, SaveIssueForm},
        valid_id,
    },
};
use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use trogon_decider::Decider;
use trogon_decider_runtime::{CommandError, ConflictRetryLimit, DecisionError, ReplayError};
use trogonai_proto::board::forms::v1;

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
            Ok(out) => Ok(out.into_state()),
            Err(
                CommandError::Decision(DecisionError::Decide(error) | DecisionError::Evolve(error))
                | CommandError::Replay(ReplayError::Evolve(error)),
            ) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    async fn form_state(&self, board: &str, id: &str) -> Result<IssueFormState> {
        form_id(board, id)?;
        self.state::<IssueFormState, v1::IssueFormEvent>(board, Family::IssueForm, id)
            .await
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
        self.submit_issue_form_intake(board, caller, submission, key, eligible, |_, _| async { Ok(None) })
            .await
            .map(|submitted| submitted.issue)
    }

    pub async fn submit_issue_form_with_triage<F, Fut, R, RFut>(
        &self,
        board: &str,
        caller: &Caller,
        submission: Submission,
        key: Option<&str>,
        eligible: F,
        resolve_reviewer: R,
    ) -> Result<triage::FormSubmission>
    where
        F: Fn(ChannelPath, BTreeSet<String>) -> Fut,
        Fut: std::future::Future<Output = Result<BTreeSet<String>>> + Send,
        R: Fn(ChannelPath, String) -> RFut,
        RFut: std::future::Future<Output = Result<Option<Caller>>> + Send,
    {
        self.submit_issue_form_intake(board, caller, submission, key, eligible, resolve_reviewer)
            .await
    }

    async fn submit_issue_form_intake<F, Fut, R, RFut>(
        &self,
        board: &str,
        caller: &Caller,
        submission: Submission,
        key: Option<&str>,
        eligible: F,
        resolve_reviewer: R,
    ) -> Result<triage::FormSubmission>
    where
        F: Fn(ChannelPath, BTreeSet<String>) -> Fut,
        Fut: std::future::Future<Output = Result<BTreeSet<String>>> + Send,
        R: Fn(ChannelPath, String) -> RFut,
        RFut: std::future::Future<Output = Result<Option<Caller>>> + Send,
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
        let triage_enabled = form.triage.enabled;
        if committed.is_none() {
            if !rendered.issue.assignees.is_empty() {
                let workloads = eligible(rendered.issue.channel.clone(), rendered.issue.assignees.clone()).await?;
                rendered.issue.status.on_assignment(!workloads.is_empty());
            }
            for artifact in &rendered.artifacts {
                self.check_form_artifact(board, caller, &form.channel, artifact).await?;
            }
        }
        let triage = if triage_enabled && committed.is_none() {
            let route = form.triage.route(&rendered.issue.labels);
            let rule_id = route.map(|rule| rule.id.clone());
            let requested_reviewer = route.map(|rule| rule.reviewer.clone());
            let reviewer = match route {
                Some(rule) => resolve_reviewer(rendered.issue.channel.clone(), rule.reviewer.clone())
                    .await?
                    .map(|caller| caller.actor()),
                None => None,
            };
            Some(triage::Intake {
                entry_id: format!("tre_{}", ulid::Ulid::generate().to_string().to_ascii_lowercase()),
                form_id: form.id.clone(),
                form_revision: form.revision,
                submission_id: issue_key.clone().unwrap_or_default(),
                rule_id,
                requested_reviewer,
                reviewer,
            })
        } else {
            None
        };
        let issue = Box::pin(self.mutate_issue(
            board,
            caller,
            Request::CreateForm {
                data: rendered.issue,
                digest: fingerprint,
                uploads: rendered.uploads,
                origin: board.into(),
                triage,
            },
            issue_key.as_deref(),
        ))
        .await?;
        let triage_entry = if triage_enabled
            && super::require_triage(&self.board_state(board).await?, caller, &issue.data.channel, false).is_ok()
        {
            let book = self.issue_book(board).await?;
            book.triage.values().find(|entry| entry.issue_id == issue.id).cloned()
        } else {
            None
        };
        Ok(triage::FormSubmission { issue, triage_entry })
    }
}
