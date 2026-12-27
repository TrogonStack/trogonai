use trogon_sandbox_egress_proxy::PolicyRejectedError;

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("invalid sandbox configuration: {0:#}")]
    Invalid(anyhow::Error),
    #[error("{0}")]
    Unsupported(String),
    #[error(
        "the command environment sets {name}, which asks for an Agent Vault runtime binding; policy-exec has no \
         sentinel injection point and its proxy answers no runtime environment, so the command is refused instead of \
         running without the binding"
    )]
    VaultBindingUnsupported { name: String },
    #[error("the egress proxy could not start: {0:#}")]
    Proxy(anyhow::Error),
    #[error("the command could not be launched: {0:#}")]
    Launch(anyhow::Error),
    #[error("the sandbox profile cannot be built: {0:#}")]
    Profile(anyhow::Error),
    #[error("interrupted before the command started")]
    Cancelled,
    #[error("the network policy was rejected: {0:?}")]
    PolicyRejectedError(PolicyRejectedError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl RuntimeError {
    /// A launch failure, typed as `Profile` when the cause is a filesystem or
    /// sandbox profile the backend could not express.
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) fn launch(error: anyhow::Error) -> Self {
        if error.chain().any(Self::is_profile_cause) {
            Self::Profile(error)
        } else {
            Self::Launch(error)
        }
    }

    #[cfg_attr(windows, allow(dead_code))]
    fn is_profile_cause(cause: &(dyn std::error::Error + 'static)) -> bool {
        #[cfg(target_os = "linux")]
        if cause.is::<trogon_sandbox_subprocess_worker::isolation::mount_plan::FsPlanError>() {
            return true;
        }
        #[cfg(target_os = "macos")]
        if cause.is::<trogon_sandbox_subprocess_worker::isolation::seatbelt::sbpl::SbplError>() {
            return true;
        }
        let _ = cause;
        false
    }

    /// Refuses a command whose environment carries a reserved Agent Vault key. The error names the key, never a value.
    pub(crate) fn refuse_vault_binding(env: &[(String, String)]) -> Result<(), Self> {
        match env
            .iter()
            .find(|(name, _)| trogon_sandbox_protocol::is_vault_binding_key(name))
        {
            Some((name, _)) => Err(Self::VaultBindingUnsupported { name: name.clone() }),
            None => Ok(()),
        }
    }

    #[cfg(unix)]
    pub(crate) fn unsupported(reason: &str) -> Self {
        Self::Unsupported(reason.to_string())
    }
}

#[cfg(test)]
mod tests;
