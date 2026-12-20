//! Project administrators read live from the project membership bucket.
//!
//! ADR#0066 gives project membership to the policy plane. Its projection is the
//! key-value bucket [`PROJECT_MEMBERSHIP_BUCKET`], one key per
//! `{hex(project)}.{hex(principal)}` whose value is the member's role. This
//! adapter only reads it, and reads it on every question: an administrator
//! removed from the bucket (deleted or purged, or given another role) stops
//! being one on the next check. There is no cache, because the questions are
//! rare (a grant revoked or a vault closed by someone who does not own it) and
//! a stale yes would let a removed administrator act.
//!
//! Anything but a live `administrator` entry is a no. A bucket that cannot be
//! read is an error, never a yes.

use async_nats::jetstream::{self, kv};
use futures::FutureExt;
use futures::future::BoxFuture;
use trogon_agent_vault_domain::domain::{PrincipalId, ProjectId};

use crate::constants::{PROJECT_ADMINISTRATOR_ROLE, PROJECT_MEMBERSHIP_BUCKET};
use crate::ports::{PortError, ProjectAdministration};

/// [`ProjectAdministration`] over the project membership bucket.
#[derive(Clone)]
pub struct KvProjectAdministration {
    bucket: kv::Store,
}

impl KvProjectAdministration {
    pub fn new(bucket: kv::Store) -> Self {
        Self { bucket }
    }

    /// Opens the bucket the policy plane maintains. It never creates it: a
    /// service that cannot see memberships must not start as if none existed.
    pub async fn open(js: &jetstream::Context) -> Result<Self, PortError> {
        let bucket = js
            .get_key_value(PROJECT_MEMBERSHIP_BUCKET)
            .await
            .map_err(|error| unavailable(format!("cannot open {PROJECT_MEMBERSHIP_BUCKET}: {error}")))?;
        Ok(Self::new(bucket))
    }
}

/// The bucket key of one membership.
pub fn membership_key(project_id: &ProjectId, principal: &PrincipalId) -> String {
    format!("{}.{}", hex(project_id.as_str()), hex(principal.as_str()))
}

fn hex(value: &str) -> String {
    use std::fmt::Write as _;
    value
        .bytes()
        .fold(String::with_capacity(value.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

fn unavailable(error: impl std::fmt::Display) -> PortError {
    PortError::Unavailable(format!("project membership bucket: {error}"))
}

impl ProjectAdministration for KvProjectAdministration {
    fn is_administrator<'a>(
        &'a self,
        project_id: &'a ProjectId,
        principal: &'a PrincipalId,
    ) -> BoxFuture<'a, Result<bool, PortError>> {
        async move {
            let entry = self
                .bucket
                .entry(membership_key(project_id, principal))
                .await
                .map_err(unavailable)?;
            Ok(entry.is_some_and(|entry| {
                entry.operation == kv::Operation::Put && entry.value.as_ref() == PROJECT_ADMINISTRATOR_ROLE.as_bytes()
            }))
        }
        .boxed()
    }
}
