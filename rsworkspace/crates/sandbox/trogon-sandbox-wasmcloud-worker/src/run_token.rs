use uuid::Uuid;

/// A fresh secret for one attempt. The workload is configured with it and the invoker presents it, so
/// a request that reached the workload by any other path is refused by the runner.
pub(crate) fn run_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}
