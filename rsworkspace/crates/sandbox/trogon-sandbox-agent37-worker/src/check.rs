use crate::Agent37ProviderError;

pub(crate) fn ensure(condition: bool, error: Agent37ProviderError) -> Result<(), Agent37ProviderError> {
    if condition { Ok(()) } else { Err(error) }
}
