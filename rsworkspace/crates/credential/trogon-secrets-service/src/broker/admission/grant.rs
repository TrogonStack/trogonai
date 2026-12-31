//! Adapter from a ConnectionGrant stream's present state to a grant
//! observation.
//!
//! The grant history owns the state. This adapter only checks that the state
//! is the exact stream named by the request and exposes its current lifecycle;
//! `NativeAdmission` still requires Activated and an unexpired lease.

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantRef;

use super::facts::{AdmissionError, ConnectionGrantRecord, GrantObservation};
use super::ports::{ConnectionGrantStateSource, GrantHistory};

/// Reads one ConnectionGrant stream through its owning history.
#[derive(Clone)]
pub struct ConnectionGrantHistory<S> {
    source: S,
}

impl<S> ConnectionGrantHistory<S> {
    pub fn new(source: S) -> Self {
        Self { source }
    }
}

impl<S> GrantHistory for ConnectionGrantHistory<S>
where
    S: ConnectionGrantStateSource,
{
    async fn grant(&self, reference: &ConnectionGrantRef) -> Result<GrantObservation, AdmissionError> {
        let record = self.source.grant_state(reference).await?;
        observe(reference, record)
    }
}

fn observe(reference: &ConnectionGrantRef, record: ConnectionGrantRecord) -> Result<GrantObservation, AdmissionError> {
    if &record.grant_ref != reference || record.stream_revision == 0 {
        return Err(AdmissionError::Denied("grant identity"));
    }
    let grant = record.grant;
    if grant.grant_id.as_option() != reference.grant_id.as_option()
        || grant.resource_parent.as_option() != reference.resource_parent.as_option()
    {
        return Err(AdmissionError::Denied("grant identity"));
    }
    let terms = grant
        .terms
        .as_option()
        .cloned()
        .ok_or(AdmissionError::Denied("grant terms"))?;
    if terms.resource_parent.as_option() != reference.resource_parent.as_option() {
        return Err(AdmissionError::Denied("grant parent"));
    }
    let lifecycle = grant
        .lifecycle
        .as_known()
        .ok_or(AdmissionError::Denied("grant lifecycle"))?;
    Ok(GrantObservation {
        grant_ref: reference.clone(),
        terms,
        lifecycle,
        stream_revision: record.stream_revision,
    })
}
