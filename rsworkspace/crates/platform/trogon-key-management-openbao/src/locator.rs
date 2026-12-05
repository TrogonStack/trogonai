#[derive(Clone, Debug)]
pub(crate) struct Locator {
    pub mount: String,
    pub name: String,
}

impl Locator {
    pub fn new(mount: String, name: String) -> Result<Self, LocatorError> {
        for segment in [&mount, &name] {
            if segment.is_empty()
                || segment.len() > 255
                || !segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Err(LocatorError);
            }
        }
        Ok(Self { mount, name })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid transit mount or key name")]
pub struct LocatorError;

#[cfg(test)]
mod tests;
