use super::*;
use crate::work::{Budget, CapabilityId, CorrelationId, EvidenceRef, OfferId, RoleId, TaskId, WORK_HISTORY_LIMIT};

#[test]
fn next_revision_rejects_writes_at_the_history_limit() {
    let stream =
        WorkStreamId::try_from(WorkScope::new("tenant", "shop", "checkout", TaskId::new("limit").unwrap()).unwrap())
            .unwrap();
    let state = WorkState::from_snapshot(WorkSnapshot {
        scope: Some(stream.scope().clone()),
        revision: Some(WORK_HISTORY_LIMIT.get()),
        phase: WorkPhase::Offered {
            offer_id: OfferId::new("offer-1").unwrap(),
            role: RoleId::new("tester").unwrap(),
            correlation: CorrelationId::new("corr-1").unwrap(),
            evidence: EvidenceRef::new("ev-1").unwrap(),
            required_capabilities: vec![CapabilityId::new("payments.test").unwrap()],
            budget: Budget::new(10),
        },
    });
    assert_eq!(
        state.next_revision(&stream, WORK_HISTORY_LIMIT),
        Err(WorkError::HistoryLimit)
    );
}
