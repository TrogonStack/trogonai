//! Human review choices require a separate grant even after a delivery hold is released.

#[cfg(unix)]
mod panel;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, ensure};
use async_nats::jetstream;
use buffa::Message;
use reqwest::StatusCode;
#[cfg(unix)]
use trogon_std::env::{ReadEnv, SystemEnv};
use trogon_team_nats::{SessionInputGrantPublisher, TrustedSessionInputGrant};
use trogonai_proto::teams::{
    AnswerSessionInputRequest, AnswerSessionInputResponse, GetSessionInputRequest, GetSessionInputResponse, ProjectId,
    TeamId, TenantId,
};

use super::{Host, TEAM, TENANT};

const GET: &str = "/trogonai.teams.v1alpha1.TeamInputService/GetSessionInput";
const ANSWER: &str = "/trogonai.teams.v1alpha1.TeamInputService/AnswerSessionInput";

impl Host {
    pub(in super::super) async fn grant_review(&self, js: &jetstream::Context, agent_id: &str) -> Result<()> {
        js.create_key_value(jetstream::kv::Config {
            bucket: "TEAM_INPUT_GRANTS".into(),
            history: 5,
            ..Default::default()
        })
        .await?;
        let publisher = SessionInputGrantPublisher::open(js, TenantId { value: TENANT.into() }).await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
        publisher
            .issue(&TrustedSessionInputGrant {
                tenant_id: TENANT.into(),
                project_id: self.project.clone(),
                team_id: TEAM.into(),
                agent_id: agent_id.to_owned(),
                person_id: self.issuer.person_id.clone(),
                expires_at: (now + Duration::from_secs(300)).as_millis().try_into()?,
            })
            .await?;
        Ok(())
    }

    /// Wait until the signed human input for `id` is visible as pending.
    pub(in super::super) async fn pending_answer(&self, id: &str, decision: &str) -> Result<AnswerSessionInputRequest> {
        Ok(self.pending_with_deadline(id, decision).await?.0)
    }

    async fn pending_with_deadline(&self, id: &str, decision: &str) -> Result<(AnswerSessionInputRequest, u64)> {
        let read = GetSessionInputRequest {
            project_id: ProjectId {
                value: self.project.clone(),
            }
            .into(),
            team_id: TeamId {
                value: Some(TEAM.into()),
            }
            .into(),
            handoff_id: Some(id.to_owned()),
            ..Default::default()
        };
        let pending = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let response = self.request(GET, read.clone()).await?;
                match response.status() {
                    StatusCode::OK => {
                        return Ok::<_, anyhow::Error>(GetSessionInputResponse::decode_from_slice(
                            &response.bytes().await?,
                        )?);
                    }
                    StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    status => anyhow::bail!("review lookup returned {status}"),
                }
            }
        })
        .await??;
        ensure!(pending.input.state.as_deref() == Some("pending") && pending.input.revision == Some(1));
        ensure!(pending.input.handoff_id == read.handoff_id && pending.input.choice.is_none());
        let expires = pending
            .input
            .expires_at_ms
            .ok_or_else(|| anyhow::anyhow!("missing review deadline"))?;
        let answer = AnswerSessionInputRequest {
            project_id: read.project_id,
            team_id: read.team_id,
            handoff_id: read.handoff_id,
            request_id: pending.input.request_id.clone(),
            expected_revision: pending.input.revision,
            decision: Some(decision.into()),
        };
        Ok((answer, expires))
    }

    pub(in super::super) async fn unattended_review(&self, id: &str) -> Result<(AnswerSessionInputRequest, Duration)> {
        let (answer, expires) = self.pending_with_deadline(id, "security").await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let remaining = Duration::from_millis(expires).saturating_sub(now);
        ensure!(!remaining.is_zero() && remaining <= Duration::from_secs(30));
        Ok((answer, remaining))
    }

    pub(in super::super) async fn reject_completed_answer(&self, answer: AnswerSessionInputRequest) -> Result<()> {
        self.post(ANSWER, answer, StatusCode::FORBIDDEN).await?;
        Ok(())
    }

    pub(in super::super) async fn reject_withdrawn_answer(&self, answer: AnswerSessionInputRequest) -> Result<()> {
        self.post(ANSWER, answer, StatusCode::NOT_FOUND).await?;
        Ok(())
    }

    pub(in super::super) async fn answer_review(&self, id: &str, decision: &str) -> Result<()> {
        self.submit_answer(self.pending_answer(id, decision).await?).await
    }

    pub(in super::super) async fn submit_registry_answer(&self, answer: AnswerSessionInputRequest) -> Result<()> {
        #[cfg(unix)]
        if let Some(socket) = SystemEnv.var_os("TROGONAI_TEAM_REVIEW_SOCKET") {
            self.reject_stale_answer(&answer).await?;
            return panel::run(self, socket, answer).await;
        }
        self.submit_answer(answer).await
    }

    pub(in super::super) async fn submit_answer(&self, answer: AnswerSessionInputRequest) -> Result<()> {
        self.reject_stale_answer(&answer).await?;
        self.confirm_answer(answer).await.map(|_| ())
    }

    async fn reject_stale_answer(&self, answer: &AnswerSessionInputRequest) -> Result<()> {
        let mut stale = answer.clone();
        stale.request_id = Some("stale".into());
        self.post(ANSWER, stale, StatusCode::CONFLICT).await?;
        Ok(())
    }

    async fn confirm_answer(&self, answer: AnswerSessionInputRequest) -> Result<Vec<u8>> {
        let pending = answer.clone();
        let decision = pending
            .decision
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing decision"))?;
        let response = self.post(ANSWER, answer, StatusCode::OK).await?;
        let answered = AnswerSessionInputResponse::decode_from_slice(&response)?.input;
        ensure!(answered.request_id == pending.request_id && answered.handoff_id == pending.handoff_id);
        ensure!(answered.revision == Some(2));
        let (state, choice) = match decision {
            "security" => ("answered", Some("security")),
            "decline" => ("declined", None),
            _ => anyhow::bail!("unexpected review decision"),
        };
        ensure!(answered.state.as_deref() == Some(state) && answered.choice.as_deref() == choice);
        Ok(response)
    }
}
