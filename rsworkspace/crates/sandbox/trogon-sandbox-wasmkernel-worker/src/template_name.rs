use std::fmt;
use std::str::FromStr;

use trogon_sandbox_contract::OciImageRef;

use crate::TemplateNameError;

/// The one image name this worker's leases use, as the broker compares it.
///
/// It names what the operator set up and is never pulled from a registry.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct TemplateName(String);

impl TemplateName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for TemplateName {
    type Err = TemplateNameError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let printable = |byte: u8| byte.is_ascii_graphic();
        // A name that does not come back from an image reference unchanged is one no lease can give.
        let reference = OciImageRef::parse_unqualified(name);
        if reference.repository.is_empty() || !name.bytes().all(printable) || reference.allowlist_string() != name {
            return Err(TemplateNameError);
        }
        Ok(Self(name.to_owned()))
    }
}

impl fmt::Display for TemplateName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests;
