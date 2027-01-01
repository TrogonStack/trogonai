use super::{
    ArtifactError, ArtifactEvent, ArtifactOutcome, ArtifactOutcomeCase, Artifacts, NewArtifact, create_artifact, v1,
    validate_artifact_ids, validate_content,
};
use thiserror::Error;
use trogon_decider::{Active, Decider, Decision, Events, WritePrecondition};

pub struct SaveTaskOutputs {
    stream_id: String,
    issue_id: String,
    task_id: String,
    epoch: u64,
    actor: String,
    now_ms: u64,
    outputs: Vec<(String, NewArtifact)>,
}

impl SaveTaskOutputs {
    pub fn new(
        issue_id: String,
        task_id: String,
        epoch: u64,
        actor: String,
        now_ms: u64,
        outputs: Vec<(String, NewArtifact)>,
    ) -> Result<Self, ArtifactError> {
        if outputs.is_empty() {
            return Err(ArtifactError::Invalid("empty task outputs"));
        }
        for (id, content) in &outputs {
            validate_content(content)?;
            validate_artifact_ids(id, &issue_id)?;
        }
        Ok(Self {
            stream_id: super::stream_id(&issue_id),
            issue_id,
            task_id,
            epoch,
            actor,
            now_ms,
            outputs,
        })
    }
}

#[derive(Debug, Error)]
pub enum SaveTaskOutputsError {
    #[error("task outputs already saved")]
    Applied(Vec<u64>),
    #[error(transparent)]
    Artifact(#[from] ArtifactError),
}

impl Decider for SaveTaskOutputs {
    type StreamId = str;
    type State = Artifacts;
    type Event = ArtifactEvent;
    type DecideError = SaveTaskOutputsError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: Active<Artifacts>, cmd: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if let Some(receipt) = state
            .task_outputs
            .iter()
            .find(|r| r.task_id == cmd.task_id && r.epoch == cmd.epoch)
        {
            return Err(SaveTaskOutputsError::Applied(receipt.numbers.clone()));
        }
        state.require_writable()?;
        let mut last_number = state.last_number;
        let mut events = Vec::with_capacity(cmd.outputs.len());
        let mut numbers = Vec::with_capacity(cmd.outputs.len());
        for (id, content) in &cmd.outputs {
            let artifact = create_artifact(last_number, &cmd.issue_id, id, &cmd.actor, cmd.now_ms, content)?;
            last_number = artifact.number;
            numbers.push(last_number);
            events.push(ArtifactEvent {
                issue_id: cmd.issue_id.clone(),
                actor: cmd.actor.clone(),
                outcome: ArtifactOutcome {
                    outcome: Some(ArtifactOutcomeCase::Saved(Box::new(artifact))),
                }
                .into(),
                ..Default::default()
            });
        }
        let last = events.last_mut().ok_or(ArtifactError::Invalid("empty task outputs"))?;
        last.task_outputs = v1::TaskOutputReceipt {
            task_id: cmd.task_id.clone(),
            epoch: cmd.epoch,
            numbers,
        }
        .into();
        Ok(Decision::events(
            Events::from_vec(events).ok_or(ArtifactError::Invalid("empty task outputs"))?,
        ))
    }
}
