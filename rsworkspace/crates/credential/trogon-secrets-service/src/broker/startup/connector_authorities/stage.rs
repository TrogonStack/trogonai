use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use trogon_credential_domain::CredentialOwnerId;
use trogonai_proto::connections::types::v1alpha1::{AuthorizationAttemptRef, ProjectResourceParent};

use crate::capsule::CapsuleServiceRegistry;
use crate::stage_custody::{
    StageCaller, StageCallerIdentity, StageMaterialAdapterError, StagedStoreAssignment, StagedStoreAssignmentSource,
};
use crate::{OwnerHolding, TenantAccount, TenantOwners};

use super::ConnectorAuthoritiesError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StagedOwnerWire {
    tenant: String,
    project: String,
    owner: String,
}

#[derive(Clone)]
pub(super) struct StagedOwnerAssignments(BTreeMap<(TenantAccount, String), CredentialOwnerId>);

impl StagedOwnerAssignments {
    pub(super) fn from_wire(wire: Vec<StagedOwnerWire>) -> Result<Self, ConnectorAuthoritiesError> {
        use ConnectorAuthoritiesError::InvalidStageStoreOwner;
        let mut owners = BTreeMap::new();
        let mut assigned = BTreeSet::new();
        for entry in wire {
            let tenant = TenantAccount::parse(&entry.tenant).map_err(|_| InvalidStageStoreOwner)?;
            let owner = CredentialOwnerId::new(entry.owner).map_err(|_| InvalidStageStoreOwner)?;
            if entry.project.trim().is_empty()
                || !assigned.insert(owner.clone())
                || owners.insert((tenant, entry.project), owner).is_some()
            {
                return Err(InvalidStageStoreOwner);
            }
        }
        Ok(Self(owners))
    }

    pub(super) async fn for_project(
        &self,
        tenant: TenantAccount,
        project: ProjectResourceParent,
        owners: &impl TenantOwners,
        callers: &impl CapsuleServiceRegistry,
    ) -> Result<ScopedStageAssignment, ConnectorAuthoritiesError> {
        use ConnectorAuthoritiesError::MissingStageStoreOwner;
        let project_id = project.project_id.as_option().ok_or(MissingStageStoreOwner)?;
        let owner = self
            .0
            .get(&(tenant.clone(), project_id.value.clone()))
            .ok_or(MissingStageStoreOwner)?;
        if owners.holding(&tenant, owner) != OwnerHolding::Held {
            return Err(MissingStageStoreOwner);
        }
        let service = callers
            .connections_service(&tenant)
            .await
            .map_err(|_| MissingStageStoreOwner)?;
        Ok(ScopedStageAssignment {
            caller: StageCallerIdentity {
                tenant,
                service: service.service().clone(),
            },
            project,
            owner: owner.clone(),
        })
    }
}

#[derive(Clone)]
pub(super) struct ScopedStageAssignment {
    pub(super) caller: StageCallerIdentity,
    project: ProjectResourceParent,
    owner: CredentialOwnerId,
}

impl StagedStoreAssignmentSource for ScopedStageAssignment {
    async fn assignment(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<StagedStoreAssignment, StageMaterialAdapterError> {
        if caller.tenant() != &self.caller.tenant
            || caller.service() != &self.caller.service
            || attempt_ref.resource_parent.as_option() != Some(&self.project)
            || attempt_ref.attempt_id.as_option().is_none_or(|id| id.value.is_empty())
        {
            return Err(StageMaterialAdapterError::Context);
        }
        Ok(StagedStoreAssignment {
            caller: self.caller.clone(),
            attempt_ref: attempt_ref.clone(),
            owner_id: self.owner.clone(),
        })
    }
}
