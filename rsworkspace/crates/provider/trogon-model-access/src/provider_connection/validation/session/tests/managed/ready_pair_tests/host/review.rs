//! Human review choices require a separate grant even after a delivery hold is released.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, ensure};
use async_nats::jetstream;
use buffa::Message;
use reqwest::StatusCode;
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

    pub(in super::super) async fn answer_review(&self, id: &str, decision: &str) -> Result<()> {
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
                        return Ok::<_, anyhow::Error>(
                            GetSessionInputResponse::decode_from_slice(&response.bytes().await?)?.input,
                        );
                    }
                    StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    status => anyhow::bail!("review lookup returned {status}"),
                }
            }
        })
        .await??;
        ensure!(pending.state.as_deref() == Some("pending") && pending.revision == Some(1));
        ensure!(pending.handoff_id == read.handoff_id && pending.choice.is_none());
        let mut answer = AnswerSessionInputRequest {
            project_id: read.project_id,
            team_id: read.team_id,
            handoff_id: read.handoff_id,
            request_id: Some("stale".into()),
            expected_revision: pending.revision,
            decision: Some(decision.into()),
        };
        self.post(ANSWER, answer.clone(), StatusCode::CONFLICT).await?;
        answer.request_id = pending.request_id.clone();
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
        Ok(())
    }
}
