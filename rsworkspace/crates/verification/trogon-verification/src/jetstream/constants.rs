pub(super) const STREAM: &str = "VERIFICATION_JOURNAL";
pub(super) const PREFIX: &str = "trogonai.verification.v1.journal";
pub(super) const MAX_RECORD: usize = 512 * 1024;
pub(super) const FILTER_HEADER: &str = "Nats-Expected-Last-Subject-Sequence-Subject";
pub(super) const PROBE: &str = "VERIFICATION_GUARD";
pub(super) const PROBE_PREFIX: &str = "trogonai.verification.v1.probe";
pub(super) const BUCKET: &str = "VERIFICATION_EVIDENCE";
pub(super) const MAX_EVIDENCE: u64 = 64 << 20;
