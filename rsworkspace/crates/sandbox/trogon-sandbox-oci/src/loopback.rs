use std::net::IpAddr;

/// Whether a `host[:port]` registry address is loopback: `localhost`, `*.localhost`,
/// `127.0.0.0/8`, or `::1`. Only such registries may be reached over plain HTTP by clients that
/// opt in to it.
pub fn is_loopback_registry(registry: &str) -> bool {
    if let Ok(ip) = registry.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    let host = match registry.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => registry,
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    let host = host.to_ascii_lowercase();
    host == "localhost" || host.ends_with(".localhost")
}

/// Pins `*.localhost` registry names to the loopback addresses (RFC 6761), because the system
/// resolver does not always answer for them (macOS does not for `oci.localhost`). Other hosts,
/// including plain `localhost`, are left to the system resolver.
pub fn resolve_localhost_names(builder: reqwest::ClientBuilder, registry: &str) -> reqwest::ClientBuilder {
    let host = match registry.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => registry,
    };
    let host = host.to_ascii_lowercase();
    if host.parse::<IpAddr>().is_ok() || host == "localhost" || !host.ends_with(".localhost") {
        return builder;
    }
    let addrs = [
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0)),
    ];
    builder.resolve_to_addrs(&host, &addrs)
}

#[cfg(test)]
mod tests;
