pub(super) const SCHEDULE: &str = "Trogon-Schedule-Id";
pub(super) const SEQUENCE: &str = "Trogon-Schedule-Occurrence-Sequence";
pub(super) const DUE: &str = "Trogon-Schedule-Occurrence-At";
pub(super) const EXPIRED: &str = "Trogon-Schedule-Occurrence-Expired";
pub(super) const STREAM: &str = "REPORT_RUNS";
pub(super) const SUBJECTS: [&str; 2] = ["trogonai.report.v1.events.*", "trogonai.report.v1.quarantine.*.*"];
