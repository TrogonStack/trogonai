use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use reqwest::Url;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ByteLimit(usize);

impl ByteLimit {
    pub fn new(bytes: usize) -> Self {
        Self(bytes)
    }

    pub fn get(self) -> usize {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AddressScope {
    #[default]
    PublicOnly,
    IncludingPrivate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostMatch {
    Exact(String),
    Subdomain(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid host rule {rule:?}: {reason}")]
pub struct HostRuleError {
    rule: String,
    reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRule {
    host: HostMatch,
    port: Option<u16>,
    scope: AddressScope,
}

impl HostRule {
    pub fn parse(rule: &str) -> Result<Self, HostRuleError> {
        let fail = |reason| HostRuleError {
            rule: rule.to_owned(),
            reason,
        };
        let (wildcard, authority) = match rule.strip_prefix("*.") {
            Some(rest) => (true, rest),
            None => (false, rule),
        };
        if authority.is_empty() || authority.contains(['/', '?', '#', '@', '*']) {
            return Err(fail("expected host or host:port"));
        }
        let url = Url::parse(&format!("http://{authority}")).map_err(|_| fail("not a host"))?;
        let host = url.host_str().ok_or_else(|| fail("no host"))?.to_owned();
        let is_address = host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok();
        if wildcard && is_address {
            return Err(fail("a wildcard cannot apply to an address"));
        }
        let host = if wildcard {
            HostMatch::Subdomain(host)
        } else {
            HostMatch::Exact(host)
        };
        Ok(Self {
            host,
            port: url.port(),
            scope: AddressScope::PublicOnly,
        })
    }

    pub fn including_private_addresses(mut self) -> Self {
        self.scope = AddressScope::IncludingPrivate;
        self
    }

    fn admits(&self, host: &str, port: u16) -> bool {
        let host_matches = match &self.host {
            HostMatch::Exact(exact) => exact == host,
            HostMatch::Subdomain(suffix) => host
                .strip_suffix(suffix.as_str())
                .is_some_and(|prefix| prefix.ends_with('.') && prefix.len() > 1),
        };
        host_matches && self.port.is_none_or(|p| p == port)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpPolicy {
    rules: Vec<HostRule>,
    request_cap: ByteLimit,
    response_cap: ByteLimit,
}

impl Default for HttpPolicy {
    fn default() -> Self {
        Self {
            rules: Vec::new(),
            request_cap: ByteLimit::new(256 * 1024),
            response_cap: ByteLimit::new(256 * 1024),
        }
    }
}

impl HttpPolicy {
    pub fn allow(mut self, rule: HostRule) -> Self {
        self.rules.push(rule);
        self
    }

    pub fn request_cap(mut self, cap: ByteLimit) -> Self {
        self.request_cap = cap;
        self
    }

    pub fn response_cap(mut self, cap: ByteLimit) -> Self {
        self.response_cap = cap;
        self
    }

    pub fn request_limit(&self) -> ByteLimit {
        self.request_cap
    }

    pub fn response_limit(&self) -> ByteLimit {
        self.response_cap
    }

    /// Rules grant access, so a host admitted by several rules gets the widest scope among
    /// them: a narrower rule for the same host never revokes a broader rule's private opt-in.
    pub(crate) fn scope_for(&self, host: &str, port: u16) -> Option<AddressScope> {
        let mut matching = self
            .rules
            .iter()
            .filter(|rule| rule.admits(host, port))
            .map(|rule| rule.scope)
            .peekable();
        matching.peek()?;
        Some(if matching.any(|s| s == AddressScope::IncludingPrivate) {
            AddressScope::IncludingPrivate
        } else {
            AddressScope::PublicOnly
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HttpDenial {
    UnsupportedScheme,
    HostNotAllowed,
    AddressNotAllowed,
    ResponseTooLarge,
}

impl fmt::Display for HttpDenial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedScheme => "denied: only http and https are allowed",
            Self::HostNotAllowed => "denied: host is not on the allowlist",
            Self::AddressNotAllowed => "denied: host resolves to a non-public address",
            Self::ResponseTooLarge => "denied: response exceeds the size cap",
        })
    }
}

pub(crate) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || a == 0
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19))
        || a >= 240)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let segments = ip.segments();
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        let [a, b] = segments[6..] else {
            return false;
        };
        let [a1, a2] = a.to_be_bytes();
        let [b1, b2] = b.to_be_bytes();
        return is_public_v4(Ipv4Addr::new(a1, a2, b1, b2));
    }
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_widest_scope_among_matching_rules_applies() {
        let exact = || HostRule::parse("api.example.test").unwrap();
        let policy = HttpPolicy::default()
            .allow(
                HostRule::parse("*.example.test")
                    .unwrap()
                    .including_private_addresses(),
            )
            .allow(exact());
        assert_eq!(
            policy.scope_for("api.example.test", 443),
            Some(AddressScope::IncludingPrivate)
        );
        assert_eq!(policy.scope_for("example.test", 443), None);

        let narrow = HttpPolicy::default().allow(exact());
        assert_eq!(
            narrow.scope_for("api.example.test", 443),
            Some(AddressScope::PublicOnly)
        );
    }
}
