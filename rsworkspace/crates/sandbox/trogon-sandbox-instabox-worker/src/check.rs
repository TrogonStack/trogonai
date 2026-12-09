use crate::InstaboxProviderError;

pub(crate) fn ensure(condition: bool, error: InstaboxProviderError) -> Result<(), InstaboxProviderError> {
    if condition { Ok(()) } else { Err(error) }
}
