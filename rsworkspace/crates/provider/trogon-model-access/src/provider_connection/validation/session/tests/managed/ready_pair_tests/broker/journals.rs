//! Journal data identities are separate from lease holders and stream provisioning.
use super::*;
use crate::provider_connection::validation::session::{
    PRIMARY_COMPLETIONS_STREAM, SENDER_RECOVERY_STREAM, primary_completion_subjects, sender_recovery_subjects,
};
use JournalRole::{CompletionReader, Recipient, Recovery, RecoveryReader, Sender};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum JournalRole {
    Sender,
    Recipient,
    Recovery,
    CompletionReader,
    RecoveryReader,
}

impl JournalRole {
    fn inbox(self) -> &'static str {
        match self {
            Self::Sender => "_INBOX.sender-data",
            Self::Recipient => "_INBOX.recipient-data",
            Self::Recovery => "_INBOX.recovery-data",
            Self::CompletionReader => "_INBOX.completion-history",
            Self::RecoveryReader => "_INBOX.recovery-history",
        }
    }
}

pub(super) struct JournalUsers(Vec<(JournalRole, KeyPair)>);

impl JournalUsers {
    pub(super) fn provision(tenant: &TenantAccount, users: &mut Vec<serde_json::Value>) -> Self {
        let mut keys = Vec::new();
        for role in [Sender, Recipient, Recovery, CompletionReader, RecoveryReader] {
            let stream = match role {
                Sender | Recipient | CompletionReader => PRIMARY_COMPLETIONS_STREAM,
                Recovery | RecoveryReader => SENDER_RECOVERY_STREAM,
            };
            let mut publish = vec![
                format!("$JS.API.STREAM.INFO.{stream}"),
                format!("$JS.API.STREAM.MSG.GET.{stream}"),
            ];
            match role {
                Sender | Recipient => publish.push(primary_completion_subjects(tenant)),
                Recovery => publish.push(sender_recovery_subjects(tenant)),
                CompletionReader | RecoveryReader => {}
            }
            let key = KeyPair::new_user();
            users.push(json!({
                "nkey": key.public_key(),
                "permissions": {"publish": publish, "subscribe": [format!("{}.>", role.inbox())]}
            }));
            keys.push((role, key));
        }
        Self(keys)
    }

    pub(super) fn key(&self, role: JournalRole) -> &KeyPair {
        &self.0.iter().find(|(candidate, _)| *candidate == role).unwrap().1
    }
}

impl Broker {
    pub(in super::super) async fn journal_context(&self, role: JournalRole) -> async_nats::jetstream::Context {
        let key = self.journals.key(role);
        async_nats::jetstream::new(self.connect(key, Some(role.inbox().into())).await)
    }
}
