//! What the network section must hold together before it is used.

use trogon_sandbox_contract::{DeniedDomain, PatternTarget, Port};
use trogon_sandbox_protocol::{destination_is_covered_by, pattern_is_covered_by};

use super::{NetworkSettings, SandboxSettings, SettingsError};

impl SandboxSettings {
    pub(super) fn validate_network(&self) -> Result<(), SettingsError> {
        let network = &self.network;
        if network.tls_terminate.is_some() && network.mitm_proxy.is_some() {
            return Err(SettingsError::new(
                "",
                "network.tlsTerminate and network.mitmProxy are mutually exclusive",
            ));
        }
        if let Some(tls) = &network.tls_terminate
            && tls.ca_cert_path.is_some() != tls.ca_key_path.is_some()
        {
            return Err(SettingsError::new(
                "network.tlsTerminate",
                "caCertPath and caKeyPath must be provided together",
            ));
        }
        let external = network.http_proxy_port.is_some() && network.socks_proxy_port.is_some();
        if external
            && let Some(tls) = &network.tls_terminate
            && (tls.ca_cert_path.is_some() || !tls.exclude_domains.is_empty() || !tls.extra_ca_cert_paths.is_empty())
        {
            return Err(SettingsError::new(
                "network.tlsTerminate",
                "tlsTerminate options need the runtime's own proxy, which httpProxyPort and socksProxyPort together replace",
            ));
        }
        if external && self.credentials.is_some() {
            return Err(SettingsError::new(
                "credentials",
                "credentials need the runtime's own proxy, which httpProxyPort and socksProxyPort together replace",
            ));
        }
        refuse_shadowed(network)
    }
}

/// Refuses a domain entry that decides nothing: an allowed domain another
/// allowed domain or a denied domain already covers, or a denied domain
/// another denied domain covers. Neither list is ordered, so of two identical
/// entries the later one is refused. Entries are named by their spelling,
/// since entries that match no host are dropped and positions would not line
/// up with the settings file.
fn refuse_shadowed(network: &NetworkSettings) -> Result<(), SettingsError> {
    let redundant = |list_len: usize, covers: &dyn Fn(usize, usize) -> bool, same: &dyn Fn(usize, usize) -> bool| {
        (0..list_len).find_map(|covered| {
            (0..list_len)
                .find(|&by| by != covered && covers(covered, by) && (!same(covered, by) || by < covered))
                .map(|by| (covered, by))
        })
    };
    let (allowed, denied) = (&network.allowed_domains, &network.denied_domains);
    if let Some((covered, by)) = redundant(
        denied.len(),
        &|covered, by| denied_covers(&denied[by], denied[covered].target(), denied[covered].port()),
        &|covered, by| denied[covered] == denied[by],
    ) {
        return Err(SettingsError::new(
            "network.deniedDomains",
            format!(
                "\"{}\" decides nothing: \"{}\" already refuses every destination it names. Remove it.",
                denied[covered], denied[by]
            ),
        ));
    }
    for domain in allowed {
        if let Some(refusing) = denied
            .iter()
            .find(|entry| denied_covers(entry, domain.target(), domain.port()))
        {
            return Err(SettingsError::new(
                "network.allowedDomains",
                format!(
                    "\"{domain}\" is never allowed: network.deniedDomains entry \"{refusing}\" refuses every destination it names. Remove one of them."
                ),
            ));
        }
    }
    if let Some((covered, by)) = redundant(
        allowed.len(),
        &|covered, by| pattern_is_covered_by(&allowed[covered], &allowed[by]),
        &|covered, by| allowed[covered] == allowed[by],
    ) {
        return Err(SettingsError::new(
            "network.allowedDomains",
            format!(
                "\"{}\" decides nothing: \"{}\" already allows every destination it names. Remove it.",
                allowed[covered], allowed[by]
            ),
        ));
    }
    Ok(())
}

/// Whether the deny entry `entry` names every destination of `target:port`.
fn denied_covers(entry: &DeniedDomain, target: &PatternTarget, port: Option<Port>) -> bool {
    destination_is_covered_by(target, port, entry.target(), entry.port())
}

#[cfg(test)]
mod tests;
