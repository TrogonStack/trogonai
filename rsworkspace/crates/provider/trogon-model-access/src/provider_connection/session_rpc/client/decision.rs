use super::{Caller, Uuid};
use axum::body::Bytes;
use trogon_identity_types::SubjectPrincipal;
use trogon_secrets_client::TenantAccount;

/// Host authorization to capture an explicitly requested decision on this request.
#[derive(Clone, Copy)]
pub struct CaptureDecision;

impl CaptureDecision {
    pub const HEADER: &str = "x-trogonai-decision-receipt";
}

/// Process-local input to the receipt issuer. The issuer must still read the
/// corresponding response through a clean EOF and validate its terminal event.
#[derive(Clone)]
pub struct DecisionRequest {
    body: Bytes,
    model: String,
    request_id: Uuid,
    connection_sha256: String,
    tenant: TenantAccount,
    person: SubjectPrincipal,
}

impl DecisionRequest {
    pub(super) fn new(body: Bytes, model: String, request_id: Uuid, pin: &str, caller: &Caller) -> Self {
        Self {
            body,
            model,
            request_id,
            connection_sha256: pin.to_owned(),
            tenant: caller.tenant.clone(),
            person: caller.person.clone(),
        }
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn request_id(&self) -> Uuid {
        self.request_id
    }

    pub fn connection_sha256(&self) -> &str {
        &self.connection_sha256
    }

    pub fn tenant(&self) -> &str {
        self.tenant.as_str()
    }

    pub fn person(&self) -> &str {
        self.person.id().as_str()
    }
}
