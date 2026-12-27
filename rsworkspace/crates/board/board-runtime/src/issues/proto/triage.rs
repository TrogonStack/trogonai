use super::{Book, IssueCodecError, IssueError, v1};
use board_domain::triage::{TriageDecision, TriageEntry, TriageState};

fn state_from_str(value: &str) -> Result<TriageState, IssueCodecError> {
    match value {
        "pending" => Ok(TriageState::Pending),
        "snoozed" => Ok(TriageState::Snoozed),
        "accepted" => Ok(TriageState::Accepted),
        "declined" => Ok(TriageState::Declined),
        "duplicate" => Ok(TriageState::Duplicate),
        _ => Err(IssueCodecError::Invalid("triage state")),
    }
}

fn decision_to_proto(value: &TriageDecision) -> v1::TriageDecision {
    v1::TriageDecision {
        outcome: value.outcome.as_str().to_owned(),
        classification: value.classification.clone(),
        assignee: value.assignee.clone(),
        reason: value.reason.clone(),
        duplicate_of_issue_id: value.duplicate_of.clone(),
        decided_by: value.decided_by.clone(),
        decided_at_ms: value.decided_at_ms,
        issue_revision: value.issue_revision,
        idempotency_key: value.idempotency_key.clone(),
    }
}

fn decision_from_proto(value: &v1::TriageDecision) -> Result<TriageDecision, IssueCodecError> {
    Ok(TriageDecision {
        outcome: state_from_str(&value.outcome)?,
        classification: value.classification.clone(),
        assignee: value.assignee.clone(),
        reason: value.reason.clone(),
        duplicate_of: value.duplicate_of_issue_id.clone(),
        decided_by: value.decided_by.clone(),
        decided_at_ms: value.decided_at_ms,
        issue_revision: value.issue_revision,
        idempotency_key: value.idempotency_key.clone(),
    })
}

pub(in crate::issues) fn entry_to_proto(value: &TriageEntry) -> v1::TriageEntry {
    v1::TriageEntry {
        id: value.id.clone(),
        issue_id: value.issue_id.clone(),
        revision: value.revision,
        form_id: value.form_id.clone(),
        form_revision: value.form_revision,
        submission_id: (!value.submission_id.is_empty()).then(|| value.submission_id.clone()),
        rule_id: value.rule_id.clone(),
        requested_reviewer: value.requested_reviewer.clone(),
        reviewer: value.reviewer.clone(),
        state: value.state.as_str().to_owned(),
        snoozed_until_ms: value.snoozed_until_ms,
        created_at_ms: value.created_at_ms,
        updated_at_ms: value.updated_at_ms,
        decision: value.decision.as_ref().map(decision_to_proto).into(),
    }
}

pub(super) fn entry_from_proto(value: &v1::TriageEntry) -> Result<TriageEntry, IssueCodecError> {
    if !crate::valid_id(&value.id, "tre_")
        || !board_domain::board::valid_issue_id(&value.issue_id)
        || value.form_id.is_empty()
    {
        return Err(IssueCodecError::Invalid("triage entry"));
    }
    Ok(TriageEntry {
        id: value.id.clone(),
        issue_id: value.issue_id.clone(),
        revision: value.revision,
        form_id: value.form_id.clone(),
        form_revision: value.form_revision,
        submission_id: value.submission_id.clone().unwrap_or_default(),
        rule_id: value.rule_id.clone(),
        requested_reviewer: value.requested_reviewer.clone(),
        reviewer: value.reviewer.clone(),
        state: state_from_str(&value.state)?,
        snoozed_until_ms: value.snoozed_until_ms,
        created_at_ms: value.created_at_ms,
        updated_at_ms: value.updated_at_ms,
        decision: value.decision.as_option().map(decision_from_proto).transpose()?,
    })
}

pub(super) fn apply_entry(book: &mut Book, entry: TriageEntry) -> Result<(), IssueError> {
    if !book.issues.contains_key(&entry.issue_id) {
        return Err(IssueError::Invalid("triage issue"));
    }
    if let Some(existing) = book.triage.get(&entry.id) {
        if existing.issue_id != entry.issue_id
            || existing.decision.is_some()
            || entry.revision != existing.revision.saturating_add(1)
        {
            return Err(IssueError::Invalid("triage transition"));
        }
    } else {
        if entry.revision != 1 || book.triage.values().any(|existing| existing.issue_id == entry.issue_id) {
            return Err(IssueError::Invalid("triage intake"));
        }
    }
    book.triage.insert(entry.id.clone(), entry);
    Ok(())
}
