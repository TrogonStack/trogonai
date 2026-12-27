use std::str::FromStr;

use trogon_sandbox_contract::{DomainPattern, PatternTarget};

use crate::allow_host_error::AllowHostError;

/// A host name, or `*.` and a name for all its subdomains.
///
/// wasmkernel takes any text for one and compares names alone, so a port or an address would silently match nothing.
#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct AllowHost(String);

impl FromStr for AllowHost {
    type Err = AllowHostError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let pattern = DomainPattern::new(name)?;
        let is_name = match pattern.target() {
            PatternTarget::Exact(host) => host.as_domain().is_some(),
            PatternTarget::Subdomains(_) => true,
            PatternTarget::Any => false,
        };
        if !is_name || pattern.port().is_some() {
            return Err(AllowHostError::NotAName);
        }
        Ok(Self(String::from(pattern)))
    }
}

impl From<AllowHost> for String {
    fn from(host: AllowHost) -> Self {
        host.0
    }
}

#[cfg(test)]
mod tests;
