/// Durable bucket for service-minted KeyRef claims.
pub const KEY_CUSTODY_KEY_REF_CLAIMS_BUCKET: &str = "key_custody_key_ref_claims";
/// Durable bucket for service-private binding validation and locator records.
pub const KEY_CUSTODY_BINDING_RECORDS_BUCKET: &str = "key_custody_binding_records";
/// Durable bucket for observed provider key state.
///
/// This is deliberately distinct from the rebuildable projection bucket so
/// rebuilding the index cannot drop a live provider veto.
pub const KEY_CUSTODY_KEY_STATE_OBSERVATIONS_BUCKET: &str = "key_custody_key_state_observations";
