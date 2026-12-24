//! [`RoleReader`] over the project membership projection.
//!
//! ADR#0120 records project roles as events and projects them into the
//! `PROJECT_MEMBERSHIPS` key-value bucket. This reader turns the current role
//! of the acting person on one project into Connector control grants.
//!
//! # Mapping
//!
//! The membership bucket knows a project and a principal and nothing about
//! tenants, and it has no platform scope. The mapping is therefore narrow:
//!
//! | project role    | grants on the parent project                         |
//! |-----------------|------------------------------------------------------|
//! | `administrator` | [`AuthorityGrant::ProjectAdmin`] and `ProjectAccess` |
//! | `member`        | [`AuthorityGrant::ProjectAccess`]                    |
//! | none, unknown   | no grant                                             |
//!
//! - Only the project named by the parent is looked up, and the grant carries
//!   the tenant of the caller's namespace and that project. The tenant is not
//!   taken from the bucket: [`LiveControlAuthority`](crate::operator_admission::LiveControlAuthority)
//!   already refuses the action unless the [`ProjectReader`](crate::operator_admission::ProjectReader)
//!   fact says the project belongs to that exact tenant and is live, before it
//!   asks this reader. A membership therefore cannot reach a project of
//!   another tenant.
//! - `PlatformOperator` and `CatalogMaintainer` are never granted. Platform and
//!   catalog parents, and any parent the action does not allow, give an empty
//!   set.
//! - A bucket value that is not exactly `administrator` or `member` is no role.
//!
//! # Liveness
//!
//! [`RoleReader`] is synchronous, so the reader serves a snapshot that a
//! background task refreshes from the bucket. A snapshot older than the
//! configured maximum age, or one never loaded, answers
//! [`AuthorityError::Unavailable`] for project scopes, so a stopped refresh or
//! an unreachable bucket can never extend a role. A revoked role stops granting
//! within one refresh interval, and never later than the maximum age after the
//! bucket became unreachable.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use async_nats::jetstream::{self, kv};
use futures::TryStreamExt as _;
use tokio::task::JoinHandle;
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};

use crate::admin::{AdminAction, AdminContext, AdminNamespace, AdminParent};
use crate::operator_admission::{
    AuthorityError, AuthorityGrant, LiveControlAuthority, OperatorAdmission, OperatorAdmissionConfigError, ParentScope,
    PrincipalReader, ProjectReader, RoleReader, TenantBinding, TenantReader, parent_scope,
};

/// How often the snapshot is refreshed and how long it may be served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectRoleRefresh {
    interval: Duration,
    max_age: Duration,
}

/// Why a refresh configuration is invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProjectRoleConfigError {
    #[error("the refresh interval must be greater than zero")]
    ZeroInterval,
    #[error("the maximum snapshot age must be at least twice the refresh interval")]
    MaxAgeTooShort,
}

impl ProjectRoleRefresh {
    pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(1);
    pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(5);

    pub fn new(interval: Duration, max_age: Duration) -> Result<Self, ProjectRoleConfigError> {
        if interval.is_zero() {
            return Err(ProjectRoleConfigError::ZeroInterval);
        }
        if max_age < interval.saturating_mul(2) {
            return Err(ProjectRoleConfigError::MaxAgeTooShort);
        }
        Ok(Self { interval, max_age })
    }
}

impl Default for ProjectRoleRefresh {
    fn default() -> Self {
        Self {
            interval: Self::DEFAULT_INTERVAL,
            max_age: Self::DEFAULT_MAX_AGE,
        }
    }
}

/// Why the bucket could not be opened or read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("project membership bucket: {0}")]
pub struct ProjectRoleSourceError(String);

#[derive(Debug, thiserror::Error)]
pub enum ProjectAdmissionError {
    #[error(transparent)]
    Memberships(#[from] ProjectRoleSourceError),
    #[error(transparent)]
    Configuration(#[from] OperatorAdmissionConfigError),
}

impl<T: TenantReader, P: PrincipalReader, J: ProjectReader>
    OperatorAdmission<LiveControlAuthority<T, P, J, KvProjectRoleReader>>
{
    /// Opens tenant-scoped control with the policy plane's role projection.
    /// The host supplies independent liveness and project ownership readers.
    pub async fn open_project_memberships(
        js: &jetstream::Context,
        prefix: impl AsRef<str>,
        tenants: T,
        principals: P,
        projects: J,
        refresh: ProjectRoleRefresh,
    ) -> Result<Self, ProjectAdmissionError> {
        let roles = KvProjectRoleReader::open(js, refresh).await?;
        Ok(Self::from_readers(
            prefix,
            TenantBinding::Subject,
            tenants,
            principals,
            projects,
            roles,
        )?)
    }
}

/// The grants one project role gives on one exact tenant project.
pub fn grants_for_role(role: ProjectRole, tenant: &str, project: &str) -> BTreeSet<AuthorityGrant> {
    let access = AuthorityGrant::ProjectAccess {
        tenant: tenant.to_owned(),
        project: project.to_owned(),
    };
    match role {
        ProjectRole::Administrator => BTreeSet::from([
            AuthorityGrant::ProjectAdmin {
                tenant: tenant.to_owned(),
                project: project.to_owned(),
            },
            access,
        ]),
        ProjectRole::Member => BTreeSet::from([access]),
    }
}

#[derive(Default)]
struct Snapshot {
    roles: HashMap<String, ProjectRole>,
    last_sequence: Option<u64>,
    refreshed_at: Option<Instant>,
}

struct Inner {
    bucket: Option<kv::Store>,
    snapshot: RwLock<Snapshot>,
    max_age: Duration,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Ok(task) = self.task.get_mut()
            && let Some(task) = task.take()
        {
            task.abort();
        }
    }
}

/// [`RoleReader`] over the `PROJECT_MEMBERSHIPS` bucket.
#[derive(Clone)]
pub struct KvProjectRoleReader {
    inner: Arc<Inner>,
}

impl KvProjectRoleReader {
    /// Opens the bucket the policy plane maintains, loads the first snapshot
    /// and starts the refresh task. It never creates the bucket: a deployment
    /// that cannot see memberships must not start as if none existed. The task
    /// stops when the last clone of the reader is dropped.
    pub async fn open(js: &jetstream::Context, refresh: ProjectRoleRefresh) -> Result<Self, ProjectRoleSourceError> {
        let bucket = js
            .get_key_value(PROJECT_MEMBERSHIP_BUCKET)
            .await
            .map_err(|error| source_error(format!("cannot open {PROJECT_MEMBERSHIP_BUCKET}: {error}")))?;
        Self::start(bucket, refresh).await
    }

    /// Like [`Self::open`], over a bucket the caller already holds.
    pub async fn start(bucket: kv::Store, refresh: ProjectRoleRefresh) -> Result<Self, ProjectRoleSourceError> {
        let inner = Arc::new(Inner {
            bucket: Some(bucket),
            snapshot: RwLock::new(Snapshot::default()),
            max_age: refresh.max_age,
            task: Mutex::new(None),
        });
        let reader = Self { inner };
        reader.refresh_now().await?;
        let weak = Arc::downgrade(&reader.inner);
        let interval = refresh.interval;
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let Some(inner) = weak.upgrade() else { return };
                // A failed refresh keeps the old snapshot and its old
                // timestamp, so it ages out instead of being extended.
                let _ = Self { inner }.refresh_now().await;
            }
        });
        if let Ok(mut slot) = reader.inner.task.lock() {
            *slot = Some(task);
        }
        Ok(reader)
    }

    /// Reads the bucket now and replaces the snapshot. On an error the
    /// snapshot, and the time it was taken, stay as they were.
    pub async fn refresh_now(&self) -> Result<(), ProjectRoleSourceError> {
        let Some(bucket) = self.inner.bucket.as_ref() else {
            return Err(source_error("no bucket"));
        };
        // `status()` serves the stream info cached when the bucket was opened,
        // so ask the server for the live one.
        let mut stream = bucket.stream.clone();
        let sequence = stream.info().await.map_err(source_error)?.state.last_sequence;
        let unchanged = self
            .inner
            .snapshot
            .read()
            .map_err(|_| source_error("snapshot lock poisoned"))?
            .last_sequence
            == Some(sequence);
        if unchanged {
            self.touch(None, sequence)?;
            return Ok(());
        }
        let keys: Vec<String> = bucket
            .keys()
            .await
            .map_err(source_error)?
            .try_collect()
            .await
            .map_err(source_error)?;
        let mut roles = HashMap::with_capacity(keys.len());
        for key in keys {
            let Some(entry) = bucket.entry(key.clone()).await.map_err(source_error)? else {
                continue;
            };
            if entry.operation != kv::Operation::Put {
                continue;
            }
            if let Some(role) = ProjectRole::from_bucket_value(entry.value.as_ref()) {
                roles.insert(key, role);
            }
        }
        self.touch(Some(roles), sequence)
    }

    fn touch(&self, roles: Option<HashMap<String, ProjectRole>>, sequence: u64) -> Result<(), ProjectRoleSourceError> {
        let mut snapshot = self
            .inner
            .snapshot
            .write()
            .map_err(|_| source_error("snapshot lock poisoned"))?;
        if let Some(roles) = roles {
            snapshot.roles = roles;
        }
        snapshot.last_sequence = Some(sequence);
        snapshot.refreshed_at = Some(Instant::now());
        Ok(())
    }

    #[cfg(test)]
    fn with_snapshot(roles: HashMap<String, ProjectRole>, refreshed_at: Option<Instant>, max_age: Duration) -> Self {
        Self {
            inner: Arc::new(Inner {
                bucket: None,
                snapshot: RwLock::new(Snapshot {
                    roles,
                    last_sequence: None,
                    refreshed_at,
                }),
                max_age,
                task: Mutex::new(None),
            }),
        }
    }

    fn role_of(&self, project: &str, principal: &str) -> Result<Option<ProjectRole>, AuthorityError> {
        let snapshot = self.inner.snapshot.read().map_err(|_| AuthorityError::Unavailable)?;
        match snapshot.refreshed_at {
            Some(at) if at.elapsed() <= self.inner.max_age => {}
            _ => return Err(AuthorityError::Unavailable),
        }
        Ok(snapshot.roles.get(&membership_key_for(project, principal)).copied())
    }
}

fn source_error(error: impl std::fmt::Display) -> ProjectRoleSourceError {
    ProjectRoleSourceError(error.to_string())
}

impl RoleReader for KvProjectRoleReader {
    fn grants(
        &self,
        context: &AdminContext,
        action: AdminAction,
        parent: &AdminParent,
    ) -> Result<BTreeSet<AuthorityGrant>, AuthorityError> {
        if !matches!(context.namespace, AdminNamespace::Tenant(_)) {
            return Ok(BTreeSet::new());
        }
        let Some(ParentScope::Project { tenant, project }) = parent_scope(context, action, parent) else {
            return Ok(BTreeSet::new());
        };
        Ok(self
            .role_of(&project, &context.principal)?
            .map(|role| grants_for_role(role, &tenant, &project))
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trogonai_proto::connections::types::v1alpha1 as types;
    use trogonai_proto::projects::projects::v1alpha1::ProjectId;

    fn connection_parent(project: &str) -> AdminParent {
        AdminParent::Connection(types::ProjectResourceParent {
            project_id: ProjectId {
                value: project.to_owned(),
            }
            .into(),
        })
    }

    fn tenant_context(tenant: &str, principal: &str) -> AdminContext {
        AdminContext {
            namespace: AdminNamespace::Tenant(tenant.to_owned()),
            principal: principal.to_owned(),
        }
    }

    fn reader(entries: &[(&str, &str, ProjectRole)]) -> KvProjectRoleReader {
        let roles = entries
            .iter()
            .map(|(project, principal, role)| (membership_key_for(project, principal), *role))
            .collect();
        KvProjectRoleReader::with_snapshot(roles, Some(Instant::now()), Duration::from_secs(60))
    }

    fn admin(tenant: &str, project: &str) -> AuthorityGrant {
        AuthorityGrant::ProjectAdmin {
            tenant: tenant.to_owned(),
            project: project.to_owned(),
        }
    }

    fn access(tenant: &str, project: &str) -> AuthorityGrant {
        AuthorityGrant::ProjectAccess {
            tenant: tenant.to_owned(),
            project: project.to_owned(),
        }
    }

    #[test]
    fn administrator_gets_admin_and_access_and_member_only_access() {
        assert_eq!(
            grants_for_role(ProjectRole::Administrator, "t", "p"),
            BTreeSet::from([admin("t", "p"), access("t", "p")])
        );
        assert_eq!(
            grants_for_role(ProjectRole::Member, "t", "p"),
            BTreeSet::from([access("t", "p")])
        );
    }

    #[test]
    fn no_role_grants_platform_authority() {
        for role in [ProjectRole::Administrator, ProjectRole::Member] {
            let grants = grants_for_role(role, "t", "p");
            assert!(!grants.contains(&AuthorityGrant::PlatformOperator));
            assert!(!grants.contains(&AuthorityGrant::CatalogMaintainer));
        }
    }

    #[test]
    fn grants_are_scoped_to_the_parent_project_and_the_caller_tenant() {
        let reader = reader(&[
            ("p1", "alice", ProjectRole::Administrator),
            ("p2", "bob", ProjectRole::Member),
        ]);
        let alice = tenant_context("t1", "alice");
        let grants = reader
            .grants(&alice, AdminAction::ReadConnection, &connection_parent("p1"))
            .unwrap();
        assert_eq!(grants, BTreeSet::from([admin("t1", "p1"), access("t1", "p1")]));
        assert!(
            reader
                .grants(&alice, AdminAction::ReadConnection, &connection_parent("p2"))
                .unwrap()
                .is_empty()
        );
        let bob = tenant_context("t2", "bob");
        assert_eq!(
            reader
                .grants(&bob, AdminAction::DisconnectConnection, &connection_parent("p2"))
                .unwrap(),
            BTreeSet::from([access("t2", "p2")])
        );
    }

    #[test]
    fn a_missing_membership_is_no_grant() {
        let reader = reader(&[("p1", "alice", ProjectRole::Administrator)]);
        let carol = tenant_context("t1", "carol");
        assert!(
            reader
                .grants(&carol, AdminAction::ReadConnection, &connection_parent("p1"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn an_action_the_parent_does_not_allow_is_no_grant() {
        let reader = reader(&[("p1", "alice", ProjectRole::Administrator)]);
        let alice = tenant_context("t1", "alice");
        assert!(
            reader
                .grants(&alice, AdminAction::PublishRelease, &connection_parent("p1"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_platform_namespace_is_no_grant() {
        let reader = reader(&[("p1", "alice", ProjectRole::Administrator)]);
        let platform = AdminContext {
            namespace: AdminNamespace::Platform,
            principal: "alice".to_owned(),
        };
        assert!(
            reader
                .grants(&platform, AdminAction::ReadConnection, &connection_parent("p1"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_snapshot_that_was_never_loaded_or_is_too_old_is_unavailable() {
        let alice = tenant_context("t1", "alice");
        let parent = connection_parent("p1");
        let never = KvProjectRoleReader::with_snapshot(HashMap::new(), None, Duration::from_secs(5));
        assert_eq!(
            never.grants(&alice, AdminAction::ReadConnection, &parent),
            Err(AuthorityError::Unavailable)
        );
        let old = Instant::now().checked_sub(Duration::from_secs(10)).expect("uptime");
        let stale = KvProjectRoleReader::with_snapshot(
            HashMap::from([(membership_key_for("p1", "alice"), ProjectRole::Administrator)]),
            Some(old),
            Duration::from_secs(5),
        );
        assert_eq!(
            stale.grants(&alice, AdminAction::ReadConnection, &parent),
            Err(AuthorityError::Unavailable)
        );
    }

    #[test]
    fn refresh_configuration_is_validated() {
        let second = Duration::from_secs(1);
        assert_eq!(
            ProjectRoleRefresh::new(Duration::ZERO, second),
            Err(ProjectRoleConfigError::ZeroInterval)
        );
        assert_eq!(
            ProjectRoleRefresh::new(second, second),
            Err(ProjectRoleConfigError::MaxAgeTooShort)
        );
        assert!(ProjectRoleRefresh::new(second, second * 2).is_ok());
    }
}
