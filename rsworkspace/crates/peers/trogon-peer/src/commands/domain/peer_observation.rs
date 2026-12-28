use chrono::{DateTime, Utc};
use trogonai_proto::peers::v1alpha1 as proto;

use super::peer_value_error::{self, PeerValueError};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PeerObservationError {
    #[error("peer availability must be specified")]
    UnspecifiedAvailability,
    #[error("peer condition must be specified when present")]
    UnspecifiedCondition,
    #[error("peer delivery capability must be specified when present")]
    UnspecifiedDeliveryCapability,
    #[error("peer activity is outside the supported timestamp range")]
    InvalidActivity,
    #[error("private role willingness must include both a role and a budget, or neither")]
    UnpairedPrivateRole,
    #[error("private role willingness requires the private role worker delivery capability")]
    PrivateRoleRequiresCapability,
    #[error("private role willingness requires ready availability")]
    PrivateRoleRequiresReady,
    #[error("private role willingness cannot include a peer condition")]
    PrivateRoleForbidsCondition,
    #[error("private role id is invalid")]
    InvalidPrivateRole(#[source] PeerValueError),
    #[error("private max budget must be positive")]
    InvalidPrivateBudget,
}

#[derive(Debug, Clone)]
pub struct PeerObservation {
    availability: proto::PeerAvailability,
    condition: Option<proto::PeerCondition>,
    active_at: Option<DateTime<Utc>>,
    delivery_capability: Option<proto::DeliveryCapability>,
    private_role_id: Option<String>,
    private_max_budget: Option<u64>,
}

impl PeerObservation {
    pub fn new(
        availability: proto::PeerAvailability,
        condition: Option<proto::PeerCondition>,
        active_at: Option<DateTime<Utc>>,
        delivery_capability: Option<proto::DeliveryCapability>,
    ) -> Result<Self, PeerObservationError> {
        if availability == proto::PeerAvailability::PEER_AVAILABILITY_UNSPECIFIED {
            return Err(PeerObservationError::UnspecifiedAvailability);
        }
        if condition == Some(proto::PeerCondition::PEER_CONDITION_UNSPECIFIED) {
            return Err(PeerObservationError::UnspecifiedCondition);
        }
        if delivery_capability == Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_UNSPECIFIED) {
            return Err(PeerObservationError::UnspecifiedDeliveryCapability);
        }
        if active_at.is_some_and(|at| {
            !(-62_135_596_800..=253_402_300_799).contains(&at.timestamp())
                || at.timestamp_subsec_nanos() >= 1_000_000_000
        }) {
            return Err(PeerObservationError::InvalidActivity);
        }
        Ok(Self {
            availability,
            condition,
            active_at,
            delivery_capability,
            private_role_id: None,
            private_max_budget: None,
        })
    }

    /// Sets or clears private role willingness.
    ///
    /// Willingness must appear as a pair. A present pair requires an explicit
    /// private role worker capability, ready availability, no condition, a
    /// trimmed nonempty control-free role of at most 128 UTF-8 bytes, and a
    /// positive budget. Omitting both clears any prior willingness.
    pub fn with_private_role(
        mut self,
        role: Option<String>,
        budget: Option<u64>,
    ) -> Result<Self, PeerObservationError> {
        match (role, budget) {
            (None, None) => {
                self.private_role_id = None;
                self.private_max_budget = None;
                Ok(self)
            }
            (Some(role), Some(budget)) => {
                if self.delivery_capability != Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER)
                {
                    return Err(PeerObservationError::PrivateRoleRequiresCapability);
                }
                if self.availability != proto::PeerAvailability::PEER_AVAILABILITY_READY {
                    return Err(PeerObservationError::PrivateRoleRequiresReady);
                }
                if self.condition.is_some() {
                    return Err(PeerObservationError::PrivateRoleForbidsCondition);
                }
                if budget == 0 {
                    return Err(PeerObservationError::InvalidPrivateBudget);
                }
                if role.trim() != role {
                    return Err(PeerObservationError::InvalidPrivateRole(
                        PeerValueError::InvalidCharacter,
                    ));
                }
                let role = peer_value_error::parse_text(role, 128).map_err(PeerObservationError::InvalidPrivateRole)?;
                self.private_role_id = Some(role);
                self.private_max_budget = Some(budget);
                Ok(self)
            }
            _ => Err(PeerObservationError::UnpairedPrivateRole),
        }
    }

    pub fn availability(&self) -> proto::PeerAvailability {
        self.availability
    }
    pub fn condition(&self) -> Option<proto::PeerCondition> {
        self.condition
    }
    pub fn active_at(&self) -> Option<DateTime<Utc>> {
        self.active_at
    }
    pub fn delivery_capability(&self) -> Option<proto::DeliveryCapability> {
        self.delivery_capability
    }
    pub fn private_role_id(&self) -> Option<&str> {
        self.private_role_id.as_deref()
    }
    pub fn private_max_budget(&self) -> Option<u64> {
        self.private_max_budget
    }
}
