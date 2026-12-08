/// How long a parked request is kept once its first token expires. Within
/// it a resume answers with that token's expiry error; past it the request
/// is gone and a resume answers like an unknown id. Both answers depend only
/// on the clock, never on whether other requests were parked meanwhile.
pub(crate) const EXPIRED_REQUEST_RETENTION_SECS: i64 = 300;
