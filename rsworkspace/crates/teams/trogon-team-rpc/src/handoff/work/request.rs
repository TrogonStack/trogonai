use super::super::opaque;
use std::collections::BTreeSet;
use std::num::NonZeroU64;

use buffa::Message;
use trogon_team::WorkStreamId;
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams as wire;

use super::{Scope, revision, stream};

pub(super) struct Offer {
    pub(super) recipient: Option<trogon_team::PrivateRecipient>,
    pub(super) offer_id: String,
    pub(super) role_id: String,
    pub(super) correlation_id: String,
    pub(super) evidence_ref: String,
    pub(super) required_capabilities: Vec<String>,
    pub(super) budget: u64,
}

pub(super) struct Claim {
    pub(super) expected: NonZeroU64,
    pub(super) role_id: String,
    pub(super) budget: u64,
}

pub(super) struct Renew {
    pub(super) expected: NonZeroU64,
    pub(super) fencing_token: u64,
}

pub(super) struct Complete {
    pub(super) expected: NonZeroU64,
    pub(super) fencing_token: u64,
    pub(super) result_id: String,
    pub(super) correlation_id: String,
    pub(super) evidence_ref: String,
}

pub(super) struct Cancel {
    pub(super) expected: NonZeroU64,
    pub(super) fencing_token: Option<u64>,
}

pub(super) enum Action {
    Offer(Offer),
    Claim(Claim),
    Renew(Renew),
    Complete(Complete),
    Cancel(Cancel),
    Get,
}

pub(super) struct Request {
    pub(super) stream: WorkStreamId,
    pub(super) action: Action,
}

fn require_scope(
    project_id: &buffa::MessageField<wire::ProjectId, buffa::Inline<wire::ProjectId>>,
    team_id: &buffa::MessageField<wire::TeamId, buffa::Inline<wire::TeamId>>,
    task_id: Option<&str>,
    scope: &Scope,
) -> Result<WorkStreamId, Error> {
    if project_id.as_option() != Some(&scope.project_id) {
        return Err(Error::Denied);
    }
    let team_id = team_id
        .as_option()
        .and_then(|id| id.value.as_deref())
        .ok_or(Error::InvalidInput)?;
    if team_id != scope.team_id {
        return Err(Error::Denied);
    }
    let task_id = task_id.filter(|id| opaque(id)).ok_or(Error::InvalidInput)?;
    stream(&scope.tenant_id, &scope.project_id.value, &scope.team_id, task_id)
}

fn required(value: Option<String>) -> Result<String, Error> {
    value.filter(|s| opaque(s)).ok_or(Error::InvalidInput)
}

impl Request {
    pub(super) fn offer(r: wire::OfferWorkRequest, scope: &Scope) -> Result<Self, Error> {
        let stream = require_scope(&r.project_id, &r.team_id, r.task_id.as_deref(), scope)?;
        let mut seen = BTreeSet::new();
        if !r.required_capabilities.iter().all(|id| opaque(id) && seen.insert(id)) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            stream,
            action: Action::Offer(Offer {
                recipient: None,
                offer_id: required(r.offer_id)?,
                role_id: required(r.role_id)?,
                correlation_id: required(r.correlation_id)?,
                evidence_ref: required(r.evidence_ref)?,
                required_capabilities: r.required_capabilities,
                budget: r.budget.unwrap_or(0),
            }),
        })
    }

    pub(super) fn claim(r: wire::ClaimWorkRequest, scope: &Scope) -> Result<Self, Error> {
        let stream = require_scope(&r.project_id, &r.team_id, r.task_id.as_deref(), scope)?;
        Ok(Self {
            stream,
            action: Action::Claim(Claim {
                expected: revision(r.expected_revision)?,
                role_id: required(r.role_id)?,
                budget: r.budget.unwrap_or(0),
            }),
        })
    }

    pub(super) fn decode(method: &str, body: &[u8], scope: &Scope) -> Result<Self, Error> {
        if body.len() > 64 * 1024 {
            return Err(Error::InvalidInput);
        }
        Ok(match method {
            "OfferWork" => {
                let r = wire::OfferWorkRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                Self::offer(r, scope)?
            }
            "ClaimWork" => {
                let r = wire::ClaimWorkRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                Self::claim(r, scope)?
            }
            "RenewWork" => {
                let r = wire::RenewWorkRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                let stream = require_scope(&r.project_id, &r.team_id, r.task_id.as_deref(), scope)?;
                Self {
                    stream,
                    action: Action::Renew(Renew {
                        expected: revision(r.expected_revision)?,
                        fencing_token: r.fencing_token.filter(|t| *t > 0).ok_or(Error::InvalidInput)?,
                    }),
                }
            }
            "CompleteWork" => {
                let r = wire::CompleteWorkRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                let stream = require_scope(&r.project_id, &r.team_id, r.task_id.as_deref(), scope)?;
                Self {
                    stream,
                    action: Action::Complete(Complete {
                        expected: revision(r.expected_revision)?,
                        fencing_token: r.fencing_token.filter(|t| *t > 0).ok_or(Error::InvalidInput)?,
                        result_id: required(r.result_id)?,
                        correlation_id: required(r.correlation_id)?,
                        evidence_ref: required(r.evidence_ref)?,
                    }),
                }
            }
            "CancelWork" => {
                let r = wire::CancelWorkRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                let stream = require_scope(&r.project_id, &r.team_id, r.task_id.as_deref(), scope)?;
                Self {
                    stream,
                    action: Action::Cancel(Cancel {
                        expected: revision(r.expected_revision)?,
                        fencing_token: match r.fencing_token {
                            None | Some(0) => None,
                            Some(token) => Some(token),
                        },
                    }),
                }
            }
            "GetWork" => {
                let r = wire::GetWorkRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                let stream = require_scope(&r.project_id, &r.team_id, r.task_id.as_deref(), scope)?;
                Self {
                    stream,
                    action: Action::Get,
                }
            }
            _ => return Err(Error::NotFound),
        })
    }
}
