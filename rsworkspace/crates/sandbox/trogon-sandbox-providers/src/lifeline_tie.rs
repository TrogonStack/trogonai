/// How a container is tied to a test process lifeline; see `BollardEngine::with_test_lifeline`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifelineTie {
    /// Labelled with the lifeline and in its PID namespace, so the kernel kills it the moment the lifeline ends.
    SharedPidNamespace,
    /// Labelled only: the test process's exit cleanup or watcher removes it, and the next test process to start a
    /// lifeline reclaims it if either could not run.
    LabelOnly,
}
