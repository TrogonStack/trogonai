use anyhow::{Context, Result, ensure};
use ipnet::IpNet;
use reqwest::{Client, Url};
use std::{
    collections::BTreeSet,
    net::{IpAddr, SocketAddr},
    sync::LazyLock,
    time::Duration,
};
use trogon_std::env::{ReadEnv, SystemEnv};

#[derive(Clone)]
pub struct Egress {
    nats_prefixes: Vec<String>,
    private_origins: BTreeSet<String>,
}

impl Default for Egress {
    fn default() -> Self {
        Self {
            nats_prefixes: vec!["board.watchers.targets".into()],
            private_origins: Default::default(),
        }
    }
}

impl Egress {
    pub fn from_environment() -> Result<Self> {
        let prefixes = SystemEnv
            .var("BOARD_WATCHER_NATS_PREFIXES")
            .unwrap_or_else(|_| "board.watchers.targets".into());
        let origins = SystemEnv.var("BOARD_WATCHER_PRIVATE_HTTP_ORIGINS").unwrap_or_default();
        Self::new(
            prefixes.split(',').map(str::trim),
            origins.split(',').map(str::trim).filter(|s| !s.is_empty()),
        )
    }
    pub fn new<'a>(
        prefixes: impl IntoIterator<Item = &'a str>,
        origins: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self> {
        let mut nats_prefixes = vec![];
        for prefix in prefixes {
            ensure!(
                !prefix.is_empty()
                    && prefix.split('.').all(|token| !token.is_empty()
                        && token
                            .bytes()
                            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))),
                "invalid watcher output prefix"
            );
            nats_prefixes.push(prefix.into());
        }
        let mut private_origins = BTreeSet::new();
        for origin in origins {
            let url = Url::parse(origin)?;
            ensure!(
                matches!(url.scheme(), "https" | "http")
                    && url.host().is_some()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.username().is_empty()
                    && url.password().is_none(),
                "expected a credential-free trusted HTTP origin"
            );
            private_origins.insert(url.origin().ascii_serialization());
        }
        Ok(Self {
            nats_prefixes,
            private_origins,
        })
    }
    pub(crate) fn permits_subject(&self, subject: &str) -> bool {
        !matches!(subject.split('.').next(),Some(token) if token.starts_with(['$', '_']) || matches!(token,"trogonai"|"a2a"|"scheduler"))
            && subject != "board.v1"
            && !subject.starts_with("board.v1.")
            && self
                .nats_prefixes
                .iter()
                .any(|prefix| subject == prefix || subject.strip_prefix(prefix).is_some_and(|s| s.starts_with('.')))
    }
    pub(crate) async fn http_client(&self, url: &Url) -> Result<Client> {
        let host = url
            .host_str()
            .context("missing watcher host")?
            .trim_start_matches('[')
            .trim_end_matches(']');
        let port = url.port_or_known_default().context("missing watcher port")?;
        let addresses = if let Ok(ip) = host.parse() {
            vec![SocketAddr::new(ip, port)]
        } else {
            tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((host, port)))
                .await??
                .collect()
        };
        ensure!(!addresses.is_empty(), "watcher host has no addresses");
        if !self.private_origins.contains(&url.origin().ascii_serialization()) {
            ensure!(
                addresses.iter().all(|addr| public_ip(addr.ip())),
                "watcher destination is outside the tenant egress policy"
            );
        }
        // Resolve once and connect to the checked addresses even if DNS changes before the handshake.
        Ok(Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .resolve_to_addrs(host, &addresses)
            .build()?)
    }
}

fn public_ip(ip: IpAddr) -> bool {
    static SPECIAL: LazyLock<Result<Vec<IpNet>, ipnet::AddrParseError>> = LazyLock::new(|| {
        [
            "0.0.0.0/8",
            "10.0.0.0/8",
            "100.64.0.0/10",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "172.16.0.0/12",
            "192.0.0.0/24",
            "192.0.2.0/24",
            "192.88.99.0/24",
            "192.168.0.0/16",
            "198.18.0.0/15",
            "198.51.100.0/24",
            "203.0.113.0/24",
            "224.0.0.0/4",
            "240.0.0.0/4",
            "2001::/23",
            "2001:db8::/32",
            "2002::/16",
            "3fff::/20",
        ]
        .iter()
        .map(|cidr| cidr.parse())
        .collect()
    });
    if let IpAddr::V6(v6) = ip
        && v6.segments()[0] >> 13 != 1
    {
        return false;
    }
    SPECIAL
        .as_ref()
        .is_ok_and(|nets| !nets.iter().any(|net| net.contains(&ip)))
}

#[cfg(test)]
mod tests;
