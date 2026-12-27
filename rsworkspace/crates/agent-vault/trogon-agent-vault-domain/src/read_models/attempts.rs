use trogonai_proto::agent_vault::{VaultUseAttemptEventCase as Case, v1alpha1};

use super::ReadModelError;
use crate::attempt::{AttemptState, AttemptStatus, evolve as evolve_attempt};
use crate::domain::{AttemptId, UseFailureReason, UseKind};

/// The non-secret detail of a successful use.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum UseDetail {
    LoginSignedIn {
        website: String,
    },
    EnvironmentBound {
        variable_name: String,
        lease_id: String,
    },
    ContactFilled,
    CardCharged {
        charge_ref: String,
        amount_minor: u64,
        currency: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AttemptOutcome {
    Pending,
    Succeeded(UseDetail),
    Failed(UseFailureReason),
}

/// The outcome of one use attempt. The password, card number and variable value
/// are not in the events, so they cannot be in the view.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VaultUseAttemptView {
    state: AttemptState,
    detail: Option<UseDetail>,
    failure: Option<UseFailureReason>,
}

impl VaultUseAttemptView {
    pub fn apply(&mut self, event: &v1alpha1::VaultUseAttemptEvent) -> Result<(), ReadModelError> {
        let next = evolve_attempt(std::mem::take(&mut self.state).into(), event)?;
        self.state = next.into();
        let failed = |reason: &buffa::EnumValue<_>| {
            UseFailureReason::try_from(reason)
                .map(Some)
                .map_err(|_| ReadModelError::UnknownValue)
        };
        match event.event.as_ref().ok_or(ReadModelError::MissingId)? {
            Case::VaultUseAttemptStarted(_) | Case::VaultUseAttemptDispatched(_) => {}
            Case::LoginSignedIn(e) => {
                self.detail = Some(UseDetail::LoginSignedIn {
                    website: e.website.clone(),
                });
            }
            Case::EnvironmentSecretBound(e) => {
                self.detail = Some(UseDetail::EnvironmentBound {
                    variable_name: e.variable_name.clone(),
                    lease_id: e.lease_id.clone(),
                });
            }
            Case::ContactFilled(_) => self.detail = Some(UseDetail::ContactFilled),
            Case::PaymentCardCharged(e) => {
                let amount = e.amount.as_option().ok_or(ReadModelError::UnknownValue)?;
                self.detail = Some(UseDetail::CardCharged {
                    charge_ref: e.processor_charge_ref.clone(),
                    amount_minor: amount.amount_minor,
                    currency: amount.currency.clone(),
                });
            }
            Case::LoginSignInFailed(e) => self.failure = failed(&e.reason)?,
            Case::EnvironmentSecretBindFailed(e) => self.failure = failed(&e.reason)?,
            Case::ContactFillFailed(e) => self.failure = failed(&e.reason)?,
            Case::PaymentCardChargeFailed(e) => self.failure = failed(&e.reason)?,
        }
        Ok(())
    }

    pub fn attempt_id(&self) -> Option<String> {
        self.state
            .attempt_id
            .as_option()
            .and_then(|id| AttemptId::parse(&id.value).ok().map(|id| id.as_str().to_owned()))
    }

    pub fn use_kind(&self) -> Option<UseKind> {
        self.state.use_kind()
    }

    /// The origin the use request named, when it named one.
    pub fn origin(&self) -> Option<String> {
        self.state.origin().map(|origin| origin.as_str().to_owned())
    }

    /// Whether the use request asked the worker to submit the form it fills.
    pub fn submit(&self) -> bool {
        self.state.submit()
    }

    pub fn item_id(&self) -> Option<String> {
        self.state.item_id().map(|id| id.as_str().to_owned())
    }

    pub fn outcome(&self) -> Option<AttemptOutcome> {
        Some(match self.state.status()? {
            AttemptStatus::Started => AttemptOutcome::Pending,
            AttemptStatus::Succeeded => AttemptOutcome::Succeeded(self.detail.clone()?),
            AttemptStatus::Failed => AttemptOutcome::Failed(self.failure?),
        })
    }
}
