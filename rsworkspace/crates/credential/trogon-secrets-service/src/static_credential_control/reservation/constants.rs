/// Operator-managed bucket for accepted static-control requests and candidate
/// reservations. The service never creates it and never stores material here.
pub const STATIC_RESERVATION_BUCKET: &str = "SECRETS_STATIC_CREDENTIAL_RESERVATIONS";

pub(super) const RESERVATION_FORMAT_VERSION: u8 = 1;

pub(super) const STORAGE_KEY_DOMAIN: &[u8] = b"trogonai/secrets/static-control-request/v1";

pub(super) const CANDIDATE_DOMAIN: &[u8] = b"trogonai/secrets/static-candidate/v1";

pub(super) const CONNECTION_DOMAIN: &[u8] = b"trogonai/secrets/static-connection/v1";

pub(super) const OPERATION_DOMAIN: &[u8] = b"trogonai/secrets/static-operation/v1";
