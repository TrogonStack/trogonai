/// Operator-managed, file-backed, non-expiring registry storage. The service
/// never creates it: an empty bucket is not evidence that no claims exist.
pub const ACCOUNT_IDENTITY_REGISTRY_BUCKET: &str = "SECRETS_ACCOUNT_IDENTITY_REGISTRY";
