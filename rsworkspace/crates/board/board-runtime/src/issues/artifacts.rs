use anyhow::{Context, Result, ensure};
use board_domain::artifact::{
    Artifact, ArtifactCommand, ArtifactError, ArtifactEvent, ArtifactOutcome, ArtifactOutcomeCase, ArtifactReceipt,
    ArtifactRequest, Artifacts, validate_artifact_ids,
};
use trogon_decider_runtime::{ConflictRetryLimit, Headers, ReadFrom, ReadStreamRequest, StreamRead};

use crate::{Family, Store, access::Caller};

impl Store {
    pub async fn artifact_media(
        &self,
        board: &str,
        caller: &Caller,
        issue: &str,
        number: u64,
        revision: u64,
        id: &str,
    ) -> Result<board_domain::artifact::v1::Upload> {
        let version = Box::pin(self.artifact_version(board, caller, issue, number, revision)).await?;
        let media = version
            .media
            .iter()
            .find(|media| media.id == id)
            .ok_or(ArtifactError::Missing)?;
        let adapter = self.aggregate(board, Family::Artifacts)?;
        let stream_id = format!("artifacts-{}", version.issue_id);
        let mut from = ReadFrom::Beginning;
        loop {
            let page = adapter
                .read_stream_bounded(
                    ReadStreamRequest {
                        stream_id: &stream_id,
                        from,
                    },
                    32,
                )
                .await?;
            let last = page.events.last().map(|record| record.stream_position);
            for record in page.events {
                if let Some(event) = record.decode::<ArtifactEvent>()?.into_decoded()
                    && event.outcome.version()? == (number, media.uploaded_revision)
                    && let Some(file) = event.uploads.into_iter().find(|file| file.name == media.name)
                {
                    Box::pin(self.get_issue_artifact(board, caller, &version.issue_id, number)).await?;
                    return Ok(file);
                }
            }
            if last == page.current_position || last.is_none() {
                return Err(ArtifactError::Missing.into());
            }
            from = ReadFrom::after(last.context("missing artifact record position")?)?;
        }
    }
    pub async fn get_issue_artifact(&self, board: &str, caller: &Caller, issue: &str, number: u64) -> Result<Artifact> {
        let issue = Box::pin(self.get_issue(board, caller, issue)).await?;
        let state = self
            .state::<Artifacts, ArtifactEvent>(board, Family::Artifacts, &format!("artifacts-{}", issue.id))
            .await?;
        Ok(state.get(number)?.clone())
    }

    pub async fn list_issue_artifacts(
        &self,
        board: &str,
        caller: &Caller,
        issue: &str,
        after: u64,
        limit: usize,
    ) -> Result<(Vec<Artifact>, Option<u64>)> {
        ensure!((1..=100).contains(&limit), ArtifactError::Invalid("page size"));
        let issue = Box::pin(self.get_issue(board, caller, issue)).await?;
        let state = self
            .state::<Artifacts, ArtifactEvent>(board, Family::Artifacts, &format!("artifacts-{}", issue.id))
            .await?;
        let mut items = state
            .list()?
            .into_iter()
            .filter(|a| a.number > after)
            .take(limit + 1)
            .collect::<Vec<_>>();
        let next = if items.len() > limit {
            items.pop();
            items.last().map(|a| a.number)
        } else {
            None
        };
        Ok((items, next))
    }

    pub async fn ordered_issue_artifacts(
        &self,
        board: &str,
        caller: &Caller,
        issue: &str,
        after: u64,
        limit: usize,
        expected_order: Option<&str>,
    ) -> Result<(Vec<Artifact>, Option<u64>, String)> {
        ensure!((1..=100).contains(&limit), ArtifactError::Invalid("page size"));
        let issue = self.get_issue(board, caller, issue).await?;
        let state = self
            .state::<Artifacts, ArtifactEvent>(board, Family::Artifacts, &format!("artifacts-{}", issue.id))
            .await?;
        let order = state.order();
        let token = Artifacts::order_token(&issue.id, &order);
        ensure!(
            expected_order.is_none_or(|expected| expected == token),
            ArtifactError::RevisionConflict
        );
        let start = if after == 0 {
            0
        } else {
            order.iter().position(|n| *n == after).ok_or(ArtifactError::Missing)? + 1
        };
        let end = (start + limit).min(order.len());
        let items = order[start..end]
            .iter()
            .map(|n| state.get(*n).cloned())
            .collect::<Result<Vec<_>, _>>()?;
        let next = (end < order.len()).then(|| order[end - 1]);
        Ok((items, next, token))
    }
    /// Revisions in the immutable journal also cover artifacts created before history was exposed.
    pub async fn artifact_versions(
        &self,
        board: &str,
        caller: &Caller,
        issue: &str,
        number: u64,
        after: u64,
        limit: usize,
    ) -> Result<(Vec<Artifact>, Option<u64>)> {
        ensure!((1..=100).contains(&limit), ArtifactError::Invalid("page size"));
        let current = self.get_issue_artifact(board, caller, issue, number).await?;
        if after >= current.revision {
            return Ok((Vec::new(), None));
        }
        let stream_id = format!("artifacts-{}", current.issue_id);
        let adapter = self.aggregate(board, Family::Artifacts)?;
        let mut versions = Vec::new();
        let mut from = ReadFrom::Beginning;
        loop {
            let page = adapter
                .read_stream_bounded(
                    ReadStreamRequest {
                        stream_id: &stream_id,
                        from,
                    },
                    64,
                )
                .await?;
            let last = page.events.last().map(|record| record.stream_position);
            for record in page.events {
                let Some(event) = record.decode::<ArtifactEvent>()?.into_decoded() else {
                    continue;
                };
                let Some(outcome) = event.outcome.into_option() else {
                    continue;
                };
                let Some(ArtifactOutcomeCase::Saved(artifact)) = outcome.outcome else {
                    continue;
                };
                if artifact.number == number && artifact.revision > after && artifact.revision <= current.revision {
                    validate_artifact_ids(&artifact.id, &artifact.issue_id)?;
                    versions.push(*artifact);
                    if versions.len() == limit {
                        break;
                    }
                }
            }
            let Some(last) = last else {
                break;
            };
            if versions.len() == limit || Some(last) == page.current_position {
                break;
            }
            from = ReadFrom::after(last)?;
        }
        self.get_issue_artifact(board, caller, &current.issue_id, number)
            .await?;
        let next = versions
            .last()
            .filter(|v| v.revision < current.revision)
            .map(|v| v.revision);
        Ok((versions, next))
    }
    pub async fn artifact_version(
        &self,
        board: &str,
        caller: &Caller,
        issue: &str,
        number: u64,
        revision: u64,
    ) -> Result<Artifact> {
        let after = revision.checked_sub(1).ok_or(ArtifactError::Missing)?;
        self.artifact_versions(board, caller, issue, number, after, 1)
            .await?
            .0
            .into_iter()
            .find(|a| a.revision == revision)
            .ok_or_else(|| ArtifactError::Missing.into())
    }
    pub async fn mutate_issue_artifact(
        &self,
        board: &str,
        caller: &Caller,
        issue: &str,
        request: ArtifactRequest,
        key: Option<&str>,
    ) -> Result<ArtifactOutcome> {
        let issue = self.editable_issue(board, caller, issue).await?;
        let stream_id = format!("artifacts-{}", issue.id);
        let adapter = self.aggregate(board, Family::Artifacts)?;
        let receipt = match key {
            Some(key) => {
                ensure!(
                    !key.trim().is_empty() && key.len() <= 256,
                    ArtifactError::Invalid("idempotency key")
                );
                Some(ArtifactReceipt {
                    key: key.into(),
                    fingerprint: request_fingerprint(&request)?,
                })
            }
            None => None,
        };
        let command = ArtifactCommand {
            stream_id,
            issue_id: issue.id,
            new_id: format!("art_{}", ulid::Ulid::generate().to_string().to_lowercase()),
            actor: caller.actor(),
            now_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
            request,
            receipt,
        };
        let snapshots = self.snapshot(board);
        let execution = snapshots
            .command(&adapter, &command)
            .with_headers(Headers::from_entries([("actor", command.actor.as_str())])?)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?);
        let result = Box::pin(execution.execute()).await;
        let (number, revision) = match result {
            Ok(result) => {
                let (_, events, _) = result.into_parts();
                return events
                    .into_iter()
                    .next()
                    .and_then(|event| event.outcome.into_option())
                    .context("artifact event is missing its outcome");
            }
            Err(error) => {
                let error = anyhow::Error::new(error);
                match error.chain().find_map(|cause| cause.downcast_ref::<ArtifactError>()) {
                    Some(ArtifactError::Applied { number, revision }) => (*number, *revision),
                    _ => return Err(error),
                }
            }
        };
        // A retry after later edits or deletion returns the exact originally accepted version.
        let mut from = ReadFrom::Beginning;
        loop {
            let page = adapter
                .read_stream_bounded(
                    ReadStreamRequest {
                        stream_id: &command.stream_id,
                        from,
                    },
                    64,
                )
                .await?;
            let last = page
                .events
                .last()
                .map(|e| e.stream_position)
                .context("artifact receipt event is missing")?;
            for record in page.events {
                if crate::issues::deletion::is_issue_fence(&record.event.r#type) {
                    continue;
                }
                let event = record
                    .decode::<ArtifactEvent>()?
                    .into_decoded()
                    .context("unexpected artifact event")?;
                if event.outcome.version()? == (number, revision)
                    && event.actor == command.actor
                    && event.receipt.as_option().is_some_and(|r| Some(r.key.as_str()) == key)
                {
                    if let Some(ArtifactOutcomeCase::Saved(artifact)) = &event.outcome.outcome {
                        validate_artifact_ids(&artifact.id, &artifact.issue_id)?;
                    }
                    return event
                        .outcome
                        .into_option()
                        .context("artifact event is missing its outcome");
                }
            }
            ensure!(Some(last) != page.current_position, "artifact receipt event is missing");
            from = ReadFrom::after(last)?;
        }
    }
}

/// Fingerprint stored in an artifact receipt so a retried request can be recognized.
fn request_fingerprint(request: &ArtifactRequest) -> Result<[u8; 32]> {
    Ok(board_domain::artifact::digest::request_fingerprint(request)?)
}

#[cfg(test)]
mod tests;
