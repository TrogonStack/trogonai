//! Restricted JetStream grants for independent approval roles.
//!
//! Launch, primary, source, turn, scheduler and exit-observer owners publish
//! only their role subjects. The read-only identity inspects history and cannot
//! grant any role. Team grants are out of scope: these subjects never include
//! `$KV.TEAM_*` or Team RPC surfaces.

use trogon_nats::MAX_SUBJECT_BYTES;

use super::{APPROVAL_STREAM, TenantAccount};

/// Distinct broker identities that share one attempt-approval stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalRole {
    /// Execution owner. May publish launch-role approval subjects.
    Launch,
    /// Model owner. May publish primary-role approval subjects.
    Primary,
    /// Source owner. May publish session-source approval subjects.
    Source,
    /// Turn owner. May publish managed-turn approval subjects.
    Turn,
    /// Scheduler. May publish start-command approval subjects.
    Scheduler,
    /// Exit observer. May publish end-command approval subjects.
    ExitObserver,
    /// Session host reader. JetStream INFO and MSG.GET only.
    ReadOnly,
}

impl ApprovalRole {
    /// Stable inbox and subject token for this role.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Launch => "launch",
            Self::Primary => "primary",
            Self::Source => "source",
            Self::Turn => "turn",
            Self::Scheduler => "scheduler",
            Self::ExitObserver => "exit-observer",
            Self::ReadOnly => "reader",
        }
    }
}

/// Publish and subscribe allow-lists plus the custom inbox prefix for one role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalPermissions {
    publish_allow: Vec<String>,
    subscribe_allow: Vec<String>,
    inbox_prefix: String,
}

/// Invalid tenant or subject budget for an approval role grant.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApprovalPermissionsError {
    #[error("approval subject exceeds {MAX_SUBJECT_BYTES} bytes")]
    SubjectTooLong,
}

impl ApprovalPermissions {
    /// Least-privilege JetStream grants for `role` under one broker tenant.
    ///
    /// `STREAM.MSG.GET` reads the whole stream, so the deployment must bind
    /// that stream to the same literal tenant used here.
    pub fn for_role(tenant: &TenantAccount, role: ApprovalRole) -> Result<Self, ApprovalPermissionsError> {
        let mut publish_allow = vec![
            format!("$JS.API.STREAM.INFO.{APPROVAL_STREAM}"),
            format!("$JS.API.STREAM.MSG.GET.{APPROVAL_STREAM}"),
        ];
        if matches!(
            role,
            ApprovalRole::Launch
                | ApprovalRole::Primary
                | ApprovalRole::Source
                | ApprovalRole::Turn
                | ApprovalRole::Scheduler
                | ApprovalRole::ExitObserver
        ) {
            publish_allow.push(format!("{tenant}.model-access.approvals.{}.*", role.as_str()));
        }
        let inbox_prefix = format!("_INBOX.{tenant}.approvals.{}", role.as_str());
        let subscribe_allow = vec![format!("{inbox_prefix}.>")];
        for subject in publish_allow
            .iter()
            .chain(subscribe_allow.iter())
            .chain(std::iter::once(&inbox_prefix))
        {
            if subject.len() > MAX_SUBJECT_BYTES {
                return Err(ApprovalPermissionsError::SubjectTooLong);
            }
        }
        Ok(Self {
            publish_allow,
            subscribe_allow,
            inbox_prefix,
        })
    }

    pub fn publish_allow(&self) -> &[String] {
        &self.publish_allow
    }

    pub fn subscribe_allow(&self) -> &[String] {
        &self.subscribe_allow
    }

    /// Value for `custom_inbox_prefix` (no trailing `.>`).
    pub fn inbox_prefix(&self) -> &str {
        &self.inbox_prefix
    }
}

#[cfg(test)]
mod tests;
