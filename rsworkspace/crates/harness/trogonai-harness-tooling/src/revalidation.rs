//! Reading the whole policy again, against the call that is about to run.
//!
//! Time passes between deciding about a call and running it: a person answers a
//! prompt, a reviewer is consulted, a queue is drained. The policy is read again
//! at the last moment, and this is that reading. Two things have to hold. An
//! answer a person just gave has to survive it, which it does as a grant scoped
//! to exactly the call they were shown. And the call about to run has to still
//! be the call that was approved, which for a command means the same settled
//! request and not merely the same command line, because the directory or the
//! shell can have moved underneath it.
//!
//! A mismatch is not a refusal a person can override. It is the tool being told
//! its own authority went stale, so the model gets a message and the ladder is
//! not consulted about widening anything.

use trogonai_harness_permissions::approval_policy::ApprovalOrigin;
use trogonai_harness_permissions::classification::ReviewTurnContext;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_types::ToolCall;

use crate::call_target::CallTargetError;
use crate::command_admission::{HumanApprovalProvenance, PermissionOutcome, ToolExecutionAuthority};
use crate::exact_approval::exact_approval_grants;
use crate::resolved_admission::{ResolvedAdmission, ResolvedAdmissionError};
use crate::vision_path::{VisionPathsUnusableError, canonical_vision_path_call};

mod constants;
use constants::{CANONICAL_IS_JSON, STALE_AUTHORITY};

/// Why a live action could not be re-read at all.
#[derive(Debug, thiserror::Error)]
pub enum RevalidationError {
    /// The ladder could not settle the call this time either.
    #[error(transparent)]
    Admission(#[from] ResolvedAdmissionError),
    /// The call's own targets could not be judged, so the approval a person
    /// gave could not be scoped to it.
    #[error(transparent)]
    Target(#[from] CallTargetError),
    /// A vision call carried an authority its own arguments no longer
    /// describe, so there is no canonical call to re-read.
    #[error(transparent)]
    VisionPaths(#[from] VisionPathsUnusableError),
}

/// What the call may do now, given what it was told it could do before.
///
/// `human_approval` is what a person answered, and nothing when nobody was
/// asked. An answer widens the grants for this one reading and is then stamped
/// back onto the outcome, so a call a person allowed does not come back needing
/// them to allow it again.
///
/// # Errors
///
/// Returns [`RevalidationError`] when the call cannot be put down the ladder,
/// when its targets cannot be judged, or when a vision call's arguments no
/// longer describe the files it was authorized to read.
pub async fn revalidate_live_action<'mutation>(
    admission: &ResolvedAdmission<'_>,
    call: &ToolCall,
    arguments: &serde_json::Value,
    review_turn: Option<ReviewTurnContext<'_>>,
    authority: &ToolExecutionAuthority<'_>,
    human_approval: HumanApprovalProvenance,
) -> Result<PermissionOutcome<'mutation>, RevalidationError> {
    let mut origin = ApprovalOrigin::Unknown;
    revalidate_live_action_recording_origin(
        admission,
        call,
        arguments,
        review_turn,
        authority,
        human_approval,
        &mut origin,
    )
    .await
}

/// Preserves the origin of the revalidated decision even when its paths were canonicalized.
///
/// # Errors
/// Returns the same errors as [`revalidate_live_action`].
#[expect(clippy::expect_used, reason = "canonical arguments are JSON built here")]
pub async fn revalidate_live_action_recording_origin<'mutation>(
    admission: &ResolvedAdmission<'_>,
    call: &ToolCall,
    arguments: &serde_json::Value,
    review_turn: Option<ReviewTurnContext<'_>>,
    authority: &ToolExecutionAuthority<'_>,
    human_approval: HumanApprovalProvenance,
    origin: &mut ApprovalOrigin,
) -> Result<PermissionOutcome<'mutation>, RevalidationError> {
    let answered: SessionGrants;
    let answered_now = if human_approval == HumanApprovalProvenance::None {
        admission.answered_now
    } else {
        answered =
            exact_approval_grants(admission.judgement, call, arguments, &SessionGrants::new(), authority).await?;
        Some(&answered)
    };
    let reread = ResolvedAdmission {
        answered_now,
        ..*admission
    };
    let outcome = match authority {
        ToolExecutionAuthority::ScopedRead(expected) => {
            let mut canonical_arguments = arguments.clone();
            if let Some(object) = canonical_arguments.as_object_mut() {
                object.insert(
                    "path".to_owned(),
                    serde_json::Value::String(expected.canonical_path().to_string_lossy().into_owned()),
                );
            }
            let mut canonical_call = call.clone();
            canonical_call.arguments_json = serde_json::to_string(&canonical_arguments).expect(CANONICAL_IS_JSON);
            match reread
                .outcome_recording_origin(&canonical_call, &canonical_arguments, review_turn, origin)
                .await?
            {
                PermissionOutcome::Admitted {
                    human_approval,
                    feedback,
                    auto_review,
                    ..
                } => PermissionOutcome::Admitted {
                    authority: ToolExecutionAuthority::ScopedRead(expected.clone()),
                    human_approval,
                    feedback,
                    auto_review,
                },
                refused => refused,
            }
        }
        ToolExecutionAuthority::VisionPaths(expected) => {
            let canonical = canonical_vision_path_call(call, expected)?;
            let canonical_arguments: serde_json::Value =
                serde_json::from_str(&canonical.arguments_json).expect(CANONICAL_IS_JSON);
            let refreshed = reread
                .outcome_recording_origin(&canonical, &canonical_arguments, review_turn, origin)
                .await?;
            let still_the_same = match &refreshed {
                PermissionOutcome::Refused { .. } => true,
                PermissionOutcome::Admitted {
                    authority: ToolExecutionAuthority::VisionPaths(actual),
                    ..
                } => expected == actual,
                // Admission always carries authority; changing its kind after review
                // invalidates the permission rather than widening it.
                PermissionOutcome::Admitted { .. } => false,
            };
            if still_the_same {
                refreshed
            } else {
                stale_authority_outcome()
            }
        }
        ToolExecutionAuthority::RunCommand(expected) => {
            let outcome = reread
                .outcome_recording_origin(call, arguments, review_turn, origin)
                .await?;
            match &outcome {
                PermissionOutcome::Refused { .. } => outcome,
                PermissionOutcome::Admitted { authority, .. } => {
                    match authority {
                        ToolExecutionAuthority::RunCommand(actual)
                            if expected.fingerprint() == actual.fingerprint() =>
                        {
                            outcome
                        }
                        // A different authority kind or command fingerprint cannot reuse
                        // the permission granted to the original request.
                        _ => stale_authority_outcome(),
                    }
                }
            }
        }
        ToolExecutionAuthority::Ordinary | ToolExecutionAuthority::FileMutation(_) => {
            reread
                .outcome_recording_origin(call, arguments, review_turn, origin)
                .await?
        }
    };

    Ok(stamped(outcome, human_approval))
}

/// The outcome with the person's own answer recorded on it.
///
/// The last two are one thing here, because only a refusal carries a failure, so an admitted
/// outcome already satisfies both.
fn stamped<'mutation>(
    outcome: PermissionOutcome<'mutation>,
    answered: HumanApprovalProvenance,
) -> PermissionOutcome<'mutation> {
    if answered == HumanApprovalProvenance::None {
        return outcome;
    }
    let PermissionOutcome::Admitted {
        authority,
        feedback,
        auto_review,
        ..
    } = outcome
    else {
        return outcome;
    };
    PermissionOutcome::Admitted {
        authority,
        human_approval: answered,
        feedback,
        auto_review,
    }
}

/// The refusal a live authority that went stale produces.
///
/// Public because the same message is what a caller holding a stale authority of its own has to
/// send, and two spellings of the same staleness would read as two different failures.
#[must_use]
pub fn stale_authority_outcome<'mutation>() -> PermissionOutcome<'mutation> {
    PermissionOutcome::tool_failure(STALE_AUTHORITY)
}
