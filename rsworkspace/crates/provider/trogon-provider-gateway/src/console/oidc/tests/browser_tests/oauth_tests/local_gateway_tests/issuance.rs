//! Connector control is the sole issuer of managed grants. A live permission,
//! owner and workload registration are required even to reuse a cached grant.
use std::{sync::Arc, time::Duration};

use async_nats::jetstream;
use buffa_types::google::protobuf::Timestamp;
use trogon_connector_control::{
    connection_grant_writer::{
        ConnectionGrantAuthorityError as Error, ConnectionGrantScope, ConnectionGrantTenantId, ConnectionGrantWriter,
        DenyAllConnectionGrantAuthority, SystemConnectionGrantClock, WorkloadConnectionGrantAuthority,
        model::{ModelInferenceAccess, ModelInferenceGrantAuthority},
    },
    connection_grants::workload::{
        WorkloadCaller, WorkloadGrantCommand, WorkloadGrantRenewal, WorkloadGrantRequest, validate_workload_grant,
    },
    connection_permissions::ConnectionPermissionReader,
    runtime::ConnectorRuntime,
};
use trogon_decider_runtime::CommandId;
use trogon_identity_types::SubjectPrincipal;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::grants::{
    state::v1alpha1::ConnectionGrant,
    v1alpha1::{ConnectionGrantLifecycle, ConnectionGrantTerms, connection_grant_terms},
};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;
use uuid::Uuid;

use super::{GatewayIdentity, enrollment::Route, now};

#[derive(Clone)]
pub(super) struct Access {
    pub identity: Arc<dyn GatewayIdentity>,
    pub claim: Option<super::claim_tests::Claim>,
    pub person: SubjectPrincipal,
    scope: ConnectionGrantScope,
    caller: WorkloadCaller,
}

#[async_trait::async_trait]
impl ModelInferenceAccess for Access {
    async fn verify_registration(&self, scope: &ConnectionGrantScope, caller: &WorkloadCaller) -> Result<(), Error> {
        if scope != &self.scope
            || caller != &self.caller
            || self.identity.spiffe_id() != caller.principal.spiffe_id
            || now().map_err(|_| Error::Denied)? >= caller.registration_expires_at.seconds
        {
            return Err(Error::Denied);
        }
        self.identity.verify(&self.person).await.map_err(|_| Error::Denied)
    }

    async fn verify_owner_access(&self, scope: &ConnectionGrantScope, owner: &types::PrincipalId) -> Result<(), Error> {
        if scope != &self.scope || self.person.principal_id().as_str() != owner.value {
            return Err(Error::Denied);
        }
        if let Some(claim) = &self.claim {
            claim.verify().await.map_err(|_| Error::Denied)?;
        }
        self.identity.verify(&self.person).await.map_err(|_| Error::Denied)
    }
}

pub(super) struct Issuance {
    pub permissions: ConnectionPermissionReader,
    pub caller: WorkloadCaller,
    pub access: Arc<Access>,
    authority: Arc<ModelInferenceGrantAuthority>,
    writer: ConnectionGrantWriter,
    connection: types::ConnectionRef,
    ceiling: types::AuthorityCeiling,
}

fn time(seconds: i64) -> Timestamp {
    Timestamp {
        seconds,
        ..Default::default()
    }
}

fn command() -> CommandId {
    CommandId::new(Uuid::new_v4())
}

impl Issuance {
    pub fn app_id(&self) -> &str {
        self.access.identity.app_id()
    }

    pub async fn open(
        js: &jetstream::Context,
        runtime: Arc<ConnectorRuntime>,
        route: &Route<'_>,
        terms: &ConnectionGrantTerms,
        permissions: ConnectionPermissionReader,
        until: i64,
        claim: Option<super::claim_tests::Claim>,
    ) -> Result<Self, ()> {
        let Some(connection_grant_terms::Holder::Workload(holder)) = &terms.holder else {
            return Err(());
        };
        let caller = WorkloadCaller {
            principal: holder.principal.as_option().cloned().ok_or(())?,
            registration_expires_at: time(until),
            confirmation_key_thumbprint: terms.confirmation_key_thumbprint.as_option().cloned().ok_or(())?,
        };
        let tenant = ConnectionGrantTenantId::new(caller.principal.tenant.as_str()).map_err(|_| ())?;
        let scope = ConnectionGrantScope::new(tenant.clone(), terms.resource_parent.as_option().cloned().ok_or(())?)
            .map_err(|_| ())?;
        let access = Arc::new(Access {
            identity: route.identity.clone(),
            claim,
            person: route.person.clone(),
            scope,
            caller: caller.clone(),
        });
        let authority = Arc::new(ModelInferenceGrantAuthority {
            tenant,
            runtime,
            permissions: permissions.clone(),
            access: access.clone(),
            binding: terms.proxy_binding.as_option().cloned().ok_or(())?,
        });
        let writer = ConnectionGrantWriter::new(
            js.clone(),
            js.get_stream("GRANTS").await.map_err(|_| ())?,
            js.get_key_value("GRANT_SNAPSHOTS").await.map_err(|_| ())?,
            "grants",
            Arc::new(DenyAllConnectionGrantAuthority),
            Arc::new(SystemConnectionGrantClock),
            Duration::from_secs(30),
        )
        .map_err(|_| ())?
        .with_workload_authority(authority.clone());
        Ok(Self {
            authority,
            permissions,
            caller,
            writer,
            access,
            connection: terms.connection_ref.as_option().cloned().ok_or(())?,
            ceiling: terms.authority_ceiling.as_option().cloned().ok_or(())?,
        })
    }

    fn request(&self, grant_id: types::ConnectionGrantId, deadline: i64) -> Result<WorkloadGrantRequest, ()> {
        Ok(WorkloadGrantRequest {
            grant_id,
            connection_ref: self.connection.clone(),
            proxy_binding_id: self.authority.binding.binding_id.as_option().cloned().ok_or(())?,
            purpose: WorkloadPurpose::ModelInference,
            provider_account: None,
            expires_at: time(deadline),
        })
    }

    pub async fn issue(&self, id: types::ConnectionGrantId, deadline: i64) -> Result<(), ()> {
        let scope = &self.access.scope;
        let request = self.request(id.clone(), deadline)?;
        let prepared = Box::pin(self.writer.prepare_workload(scope, &self.caller, command(), &request))
            .await
            .map_err(|_| ())?;
        Box::pin(self.writer.activate_workload(
            scope,
            &self.caller,
            command(),
            &WorkloadGrantCommand { grant_id: id },
            prepared.stream_revision,
        ))
        .await
        .map_err(|_| ())?;
        Ok(())
    }

    pub async fn renew(&self, id: types::ConnectionGrantId, deadline: i64, revision: u64) -> Result<(), ()> {
        let request = WorkloadGrantRenewal {
            grant_id: id,
            expires_at: time(deadline),
        };
        Box::pin(
            self.writer
                .renew_workload(&self.access.scope, &self.caller, command(), &request, revision),
        )
        .await
        .map_err(|_| ())?;
        Ok(())
    }

    pub async fn validate(&self, grant: &ConnectionGrant) -> Result<(), ()> {
        if grant.lifecycle.as_known() != Some(ConnectionGrantLifecycle::Activated)
            || grant.resource_parent.as_option() != Some(self.access.scope.resource_parent())
            || grant.terms.authority_ceiling.as_option() != Some(&self.ceiling)
        {
            return Err(());
        }
        let request = self.request(
            grant.grant_id.as_option().cloned().ok_or(())?,
            grant.terms.expires_at.seconds,
        )?;
        let facts = self
            .authority
            .authorize_workload_prepare(&self.access.scope, &self.caller, &request)
            .await
            .map_err(|_| ())?;
        validate_workload_grant(&grant.terms, &facts, &self.caller, &time(now()?)).map_err(|_| ())
    }
}
