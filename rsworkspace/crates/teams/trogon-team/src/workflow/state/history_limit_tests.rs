use super::*;
use crate::workflow::{AgentId, JobId, RequestId, StepDef, StepId, WORKFLOW_HISTORY_LIMIT};

#[test]
fn next_revision_rejects_writes_at_the_history_limit() -> Result<(), Box<dyn std::error::Error>> {
    let stream = WorkflowStreamId::try_from(JobScope::new("tenant", "shop", "checkout", JobId::new("limit")?)?)?;
    let plan = JobPlan::new(
        RequestId::new("req")?,
        vec![StepDef {
            id: StepId::new("only")?,
            assignee: AgentId::new("remy")?,
            depends_on: vec![],
        }],
        vec![],
    )?;
    let state = WorkflowState::from_snapshot(WorkflowSnapshot {
        scope: Some(stream.scope().clone()),
        revision: Some(WORKFLOW_HISTORY_LIMIT.get()),
        phase: WorkflowPhase::Open {
            plan,
            steps: BTreeMap::new(),
            panels: BTreeMap::new(),
        },
    });
    assert_eq!(
        state.next_revision(&stream, WORKFLOW_HISTORY_LIMIT),
        Err(WorkflowError::HistoryLimit)
    );
    Ok(())
}
