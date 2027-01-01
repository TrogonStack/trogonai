//! Replica-local coordination for admitted on-demand refreshes (ADR 0095).
//! The credential journal remains the authority across replicas and restarts.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use buffa::Message as _;
use tokio::sync::watch;
use tokio::time::Instant;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::provider_app_parent::Scope;
use trogonai_credential_broker_proto::v1alpha1::acquisition_method::Method;
use trogonai_secrets_credentials_proto::v1alpha1::{RefreshRejectionReason, RefreshTrigger};

use crate::broker::ports::CustodyMaterialRequest;
use crate::constants::{OAUTH_APP_REFRESH_LIMIT, OAUTH_REFRESH_BACKOFF};

use super::{
    AdmittedOAuthMaterialError, BrokerMaterialError, RefreshRequest, RefreshRunner, RefreshSettlement,
    pre_dispatch_error,
};

#[derive(Clone, Default)]
pub(crate) struct OAuthRefreshManager(Arc<Mutex<HashMap<App, Budget>>>);

#[derive(Clone, Eq, Hash, PartialEq)]
enum App {
    Platform(String),
    Project {
        tenant: String,
        project: String,
        id: String,
    },
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct Generation {
    tenant: String,
    connection: Vec<u8>,
    role: String,
    authorization: u64,
    credential: u64,
}

impl Generation {
    fn from_admission(request: &CustodyMaterialRequest) -> Option<(App, Self)> {
        let tenant = &request
            .operation
            .acquisition_ref
            .as_option()?
            .tenant_id
            .as_option()?
            .value;
        let acceptance = &request.acceptance;
        let Method::StoredOauth(grant) = acceptance.method.as_option()?.method.as_ref()? else {
            return None;
        };
        let connection = acceptance.connection_ref.as_option()?;
        let role = &acceptance.credential_role.as_option()?.value;
        let app = grant.provider_app_ref.as_option()?;
        let id = app.provider_app_id.as_option()?.value.clone();
        if id.is_empty()
            || tenant.is_empty()
            || role.is_empty()
            || connection.connection_id.as_option()?.value.is_empty()
            || request.credential_generation == 0
            || acceptance.authorization_generation == 0
        {
            return None;
        }
        let app = match app.resource_parent.as_option()?.scope.as_ref()? {
            Scope::Platform(_) => App::Platform(id),
            Scope::Project(parent) if parent.as_ref() == connection.resource_parent.as_option()? => App::Project {
                tenant: tenant.clone(),
                project: parent.project_id.as_option()?.value.clone(),
                id,
            },
            Scope::Project(_) => return None,
        };
        Some((
            app,
            Self {
                tenant: tenant.clone(),
                connection: connection.encode_to_vec(),
                role: role.clone(),
                authorization: acceptance.authorization_generation,
                credential: request.credential_generation,
            },
        ))
    }
}

#[derive(Clone, Copy)]
enum Notice {
    Pending,
    Committed(u64),
    ReconnectRequired,
}

#[derive(Default)]
struct Budget {
    active: HashMap<Generation, watch::Receiver<Notice>>,
    retry_at: Option<Instant>,
}

struct Leader<'a> {
    manager: &'a OAuthRefreshManager,
    app: App,
    key: Generation,
    sender: watch::Sender<Notice>,
}

enum Admission<'a> {
    Lead(Leader<'a>),
    Wait(watch::Receiver<Notice>),
}

impl OAuthRefreshManager {
    fn admit(&self, request: &CustodyMaterialRequest) -> Result<Admission<'_>, BrokerMaterialError> {
        let (app, key) = Generation::from_admission(request).ok_or(BrokerMaterialError::Denied)?;
        let mut apps = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        apps.retain(|_, budget| !budget.active.is_empty() || budget.retry_at.is_some_and(|at| at > now));
        let budget = apps.entry(app.clone()).or_default();
        if let Some(receiver) = budget.active.get(&key) {
            return Ok(Admission::Wait(receiver.clone()));
        }
        // Leave capacity for other tenants on a shared platform app. Refuse
        // excess work before writing intent or holding a sealing lease.
        if budget.retry_at.is_some_and(|at| at > now)
            || budget.active.len() >= OAUTH_APP_REFRESH_LIMIT
            || (matches!(app, App::Platform(_))
                && budget.active.keys().filter(|other| other.tenant == key.tenant).count()
                    >= OAUTH_APP_REFRESH_LIMIT / 2)
        {
            return Err(BrokerMaterialError::Unavailable);
        }
        let (sender, receiver) = watch::channel(Notice::Pending);
        budget.active.insert(key.clone(), receiver);
        Ok(Admission::Lead(Leader {
            manager: self,
            app,
            key,
            sender,
        }))
    }

    pub(super) async fn refresh(
        &self,
        request: &CustodyMaterialRequest,
        runner: &impl RefreshRunner,
    ) -> Result<u64, AdmittedOAuthMaterialError> {
        let leader = match self.admit(request)? {
            Admission::Lead(leader) => leader,
            Admission::Wait(mut receiver) => {
                // Only the sender owns the durable refresh. A cancelled or
                // uncertain sender cannot turn a waiter into another sender.
                receiver.changed().await.map_err(|_| BrokerMaterialError::Unavailable)?;
                return match *receiver.borrow() {
                    Notice::Committed(generation) => Ok(generation),
                    Notice::ReconnectRequired => Err(BrokerMaterialError::ReconnectRequired.into()),
                    Notice::Pending => Err(BrokerMaterialError::Unavailable.into()),
                };
            }
        };
        let settlement = runner
            .refresh(RefreshRequest {
                material: request.clone(),
                trigger: RefreshTrigger::OnDemand,
            })
            .await?;
        match settlement {
            RefreshSettlement::Committed { bundle_generation, .. } => {
                if request.credential_generation.checked_add(1) != Some(bundle_generation) {
                    return Err(BrokerMaterialError::IntegrityFailure.into());
                }
                // Each recipient must read and seal for its own admission.
                leader.sender.send_replace(Notice::Committed(bundle_generation));
                Ok(bundle_generation)
            }
            RefreshSettlement::NotDispatched { reason } => Err(pre_dispatch_error(reason).into()),
            RefreshSettlement::OutcomeUnknown { .. } => Err(AdmittedOAuthMaterialError::RefreshOutcomeUnknown),
            RefreshSettlement::InvalidGrant { .. } | RefreshSettlement::AuthorityWidened { .. } => {
                leader.sender.send_replace(Notice::ReconnectRequired);
                Err(BrokerMaterialError::ReconnectRequired.into())
            }
            RefreshSettlement::Rejected { reason, retry_after } => match reason {
                RefreshRejectionReason::ProviderRateLimited => {
                    leader.back_off(retry_after);
                    Err(BrokerMaterialError::Unavailable.into())
                }
                RefreshRejectionReason::ProviderUnreachable => Err(BrokerMaterialError::Unavailable.into()),
                _ => Err(BrokerMaterialError::Denied.into()),
            },
        }
    }
}

impl Leader<'_> {
    fn back_off(&self, retry_after: Option<Duration>) {
        let delay = retry_after.filter(|d| !d.is_zero()).unwrap_or(OAUTH_REFRESH_BACKOFF);
        let now = Instant::now();
        let retry_at = now.checked_add(delay).unwrap_or(now + OAUTH_REFRESH_BACKOFF);
        let mut apps = self.manager.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(budget) = apps.get_mut(&self.app) {
            budget.retry_at = budget.retry_at.max(Some(retry_at));
        }
    }
}

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        let mut apps = self.manager.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(budget) = apps.get_mut(&self.app) {
            budget.active.remove(&self.key);
            if budget.active.is_empty() && budget.retry_at.is_none() {
                apps.remove(&self.app);
            }
        }
    }
}
