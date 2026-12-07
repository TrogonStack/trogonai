/// Operator-managed custody-private bucket for static request commitments.
pub const STATIC_RESERVATION_BUCKET: &str = "SECRETS_STATIC_CREDENTIAL_RESERVATIONS";

pub(super) const LEGACY_FORMAT_VERSION: u8 = 1;
pub(super) const PROOF_FORMAT_VERSION: u8 = 2;
pub(super) const PRIVATE_PROOF_PREFIX: &str = "static-control.";
pub(super) const STATIC_RESERVATION_STREAM: &str = "SECRETS_STATIC_RESERVATION_HISTORY";
pub(super) const STATIC_RESERVATION_SUBJECT: &str = "secrets-static-reservation";
pub(super) const STATIC_RESERVATION_SNAPSHOTS: &str = "SECRETS_STATIC_RESERVATION_SNAPSHOTS";

pub(super) const STORAGE_KEY_DOMAIN: &[u8] = b"trogonai/secrets/static-control-request/v1";

pub(super) const CONNECTION_DOMAIN: &[u8] = b"trogonai/secrets/static-connection/v1";

pub(super) const OPERATION_DOMAIN: &[u8] = b"trogonai/secrets/static-operation/v1";
