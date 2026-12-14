pub struct ExecutionRuntime;

#[derive(Debug, thiserror::Error)]
#[error("scheduler execution is unavailable")]
pub struct ExecutionRuntimeError;

impl ExecutionRuntime {
    pub async fn provision(_client: async_nats::Client, _store: &crate::Store) -> Result<Self, ExecutionRuntimeError> {
        Ok(Self)
    }

    pub async fn run(self) -> Result<(), ExecutionRuntimeError> {
        std::future::pending().await
    }
}
