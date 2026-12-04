/// A host process associated with an invocation that might still be running.
#[derive(Debug, Clone)]
pub struct HostIncarnation {
    pub host: String,
    pub started_at: Option<String>,
}
