/// A lease asked for a CPU size (`vcpu_millis`) on a worker whose container engine cannot set a CPU limit. The worker
/// does not advertise `vcpu_millis` there, so only a request that skipped placement reaches this refusal.
#[derive(Debug, thiserror::Error)]
#[error(
    "this worker cannot honor vcpu_millis: its container engine cannot set a CPU limit \
     (no CPU CFS scheduler or cgroup cpu controller)"
)]
pub struct CpuLimitUnsupportedError;
