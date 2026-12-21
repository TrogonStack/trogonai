use anyhow::Result;
use async_nats::Client;
use std::{collections::HashMap, sync::Arc, time::Instant};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_actor_agent::TerminalFrame;
use trogon_sandbox_contract::{
    LeaseId, TerminalError, TerminalId, TerminalOp, TerminalOutput, TerminalRequest, TerminalResponse,
};
use trogon_sandbox_darwin_runtime::{GuestControl, TerminalStream};
use trogon_sandbox_protocol::{
    ActivitySignal, MAX_TERMINALS_PER_LEASE, TerminalReplayRing, subjects, terminal_output_bytes, terminal_output_seq,
    terminal_replay_bytes_from_env,
};
use trogon_std::env::SystemEnv;

struct Session {
    lease: LeaseId,
    replay: Mutex<TerminalReplayRing>,
}

pub struct Terminals {
    sessions: Mutex<HashMap<TerminalId, Arc<Session>>>,
    client: Client,
    replay_bytes: usize,
}

impl Terminals {
    pub async fn active_on(&self, lease: &LeaseId) -> bool {
        self.sessions
            .lock()
            .await
            .values()
            .any(|session| &session.lease == lease)
    }
    pub fn new(client: Client) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            client,
            sessions: Mutex::default(),
            replay_bytes: terminal_replay_bytes_from_env(&SystemEnv)?,
        }))
    }

    pub async fn handle(
        self: &Arc<Self>,
        control: &GuestControl,
        req: &TerminalRequest,
        stop: CancellationToken,
    ) -> Result<TerminalResponse> {
        let mut sessions = self.sessions.lock().await;
        if let Some(session) = sessions.get(&req.terminal_id) {
            if session.lease != req.lease_id {
                return Ok(TerminalResponse::Failed(TerminalError::IdInUse));
            }
            if let TerminalOp::Open { resume_from, .. } | TerminalOp::Attach { resume_from } = &req.op {
                let entry = session.clone();
                drop(sessions);
                let replay = entry.replay.lock().await;
                let frames = if matches!(req.op, TerminalOp::Attach { .. }) {
                    match replay.recovery_frames(*resume_from) {
                        Ok(frames) => frames,
                        Err(error) => return Ok(TerminalResponse::Failed(error)),
                    }
                } else {
                    replay.reattach_frames(*resume_from)?
                };
                for frame in frames {
                    self.publish(&req.terminal_id, &frame).await?;
                }
                return Ok(TerminalResponse::Opened {
                    terminal_id: req.terminal_id.clone(),
                });
            }
            drop(sessions);
            return control.terminal_op(req).await;
        }
        match &req.op {
            TerminalOp::Close => return Ok(TerminalResponse::Done),
            TerminalOp::Open { .. } => {}
            _ => return Ok(TerminalResponse::Failed(TerminalError::NotFound)),
        }
        if sessions
            .values()
            .filter(|session| session.lease == req.lease_id)
            .count()
            >= MAX_TERMINALS_PER_LEASE
        {
            return Ok(TerminalResponse::Failed(TerminalError::TooManyTerminals {
                max: MAX_TERMINALS_PER_LEASE as u32,
            }));
        }
        let (reply, stream) = control.terminal_open(req).await?;
        if let Some(stream) = stream {
            let id = req.terminal_id.clone();
            let session = Arc::new(Session {
                lease: req.lease_id.clone(),
                replay: Mutex::new(TerminalReplayRing::new(self.replay_bytes)),
            });
            sessions.insert(id.clone(), session.clone());
            let this = self.clone();
            tokio::spawn(async move {
                if let Err(error) = this.pump(&id, &session, stream, stop).await {
                    tracing::warn!(%error, "Darwin terminal output ended");
                }
                this.sessions.lock().await.remove(&id);
            });
        }
        Ok(reply)
    }

    async fn publish(&self, id: &TerminalId, output: &TerminalOutput) -> Result<()> {
        self.client
            .publish(subjects::terminal_output(id), serde_json::to_vec(output)?.into())
            .await?;
        Ok(())
    }

    async fn pump(
        &self,
        id: &TerminalId,
        session: &Session,
        mut stream: TerminalStream,
        stop: CancellationToken,
    ) -> Result<()> {
        let mut next = 0u64;
        let activity = ActivitySignal::default();
        loop {
            let frame =
                tokio::select! { () = stop.cancelled() => None, frame = stream.next_frame() => frame.ok().flatten() };
            let output = match frame {
                Some(TerminalFrame::Output(output)) => output,
                Some(TerminalFrame::Response(_)) => continue,
                None => TerminalOutput::Exit {
                    seq: next,
                    exit_code: None,
                },
            };
            let seq = terminal_output_seq(&output);
            next = seq.saturating_add(1);
            let mut replay = session.replay.lock().await;
            if let Some(data) = terminal_output_bytes(&output) {
                replay.push(seq, &data);
            }
            self.publish(id, &output).await?;
            drop(replay);
            if matches!(output, TerminalOutput::Exit { .. }) {
                return Ok(());
            }
            if activity.due(Instant::now()) {
                self.client
                    .publish(subjects::worker_lease_activity(&session.lease), bytes::Bytes::new())
                    .await?;
            }
        }
    }
}
