//! The grants that stand for exactly the call a person just approved.
//!
//! A grant is keyed the way a later lookup will key it, which is what
//! [`SessionGrants::allow_call`] already does: the permission name a tool
//! belongs to rather than the tool, and a command's own shell identity rather
//! than the directory it happened to run in.

use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_types::ToolCall;

use crate::call_target::{CallJudgement, CallTargetError};
use crate::command_admission::{AdmissionFingerprint, CommandExecutionAuthority, ToolExecutionAuthority};
use crate::tool_admission::CallPermissionIdentity;

impl CommandExecutionAuthority {
    /// The request this authority was given for, however far it goes.
    ///
    /// Both kinds of command authority name one settled request, and a caller comparing what
    /// was approved against what is about to run cares only about that.
    #[must_use]
    pub const fn fingerprint(&self) -> &AdmissionFingerprint {
        match self {
            Self::DirectOnly(fingerprint) | Self::ShellAllowed { fingerprint, .. } => fingerprint,
        }
    }
}

/// `local` plus whatever stands for the one change a person just approved.
///
/// Split out of [`exact_approval_grants`] because a change to a file is the one
/// authority whose approval is scoped by what the person was offered rather
/// than by re-reading the call, so a caller holding only the change can widen
/// for it without a call's targets to judge.
#[must_use]
pub fn exact_file_mutation_grants(local: &SessionGrants, authority: &ToolExecutionAuthority<'_>) -> SessionGrants {
    let mut grants = local.clone();
    let ToolExecutionAuthority::FileMutation(authorization) = authority else {
        return grants;
    };
    let Some(offer) = authorization.grant_offer() else {
        return grants;
    };
    for grant in offer.grants() {
        grants.allow(grant.clone());
    }
    grants
}

/// `local` plus whatever stands for the call a person just approved.
///
/// # Errors
///
/// Returns [`CallTargetError`] when the call's own targets cannot be judged,
/// which is the same failure judging it the first time would have produced.
pub async fn exact_approval_grants(
    judgement: &CallJudgement<'_>,
    call: &ToolCall,
    arguments: &serde_json::Value,
    local: &SessionGrants,
    authority: &ToolExecutionAuthority<'_>,
) -> Result<SessionGrants, CallTargetError> {
    let mut grants = local.clone();
    match authority {
        ToolExecutionAuthority::FileMutation(_) => {
            return Ok(exact_file_mutation_grants(local, authority));
        }
        ToolExecutionAuthority::Ordinary | ToolExecutionAuthority::RunCommand(_) => {
            let identity = CallPermissionIdentity::of(judgement.registry, &call.name, arguments);
            for entry in judgement.targets(&call.name, arguments).await?.iter() {
                grants.allow_call(&identity, entry.target.as_str());
            }
        }
        ToolExecutionAuthority::ScopedRead(read) => {
            if let Some(path) = read.canonical_path().to_str() {
                let identity = CallPermissionIdentity::of(judgement.registry, &call.name, arguments);
                grants.allow_call(&identity, path);
            }
        }
        ToolExecutionAuthority::VisionPaths(vision) => {
            for target in &vision.targets {
                grants.allow_call(&call.name, &target.canonical_path);
            }
        }
    }
    Ok(grants)
}
