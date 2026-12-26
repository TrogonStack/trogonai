use trogon_sandbox_contract::EnvVarName;

/// The variables do not form an [`Env`](crate::Env).
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
pub enum EnvError {
    #[error("the value of {0} holds a NUL byte")]
    Nul(EnvVarName),
}
