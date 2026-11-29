use trogon_sandbox_contract::ProxyUid;

/// A workload user that cannot run next to the egress proxy, whose uid the
/// redirect exempts: it is that uid, or it is not a numeric uid that could be
/// compared with it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProxyUidWorkloadError {
    #[error("user: {user:?} is the egress proxy uid {uid}; the workload must run as a different uid")]
    IsProxyUid { user: String, uid: ProxyUid },
    #[error(
        "user: {user:?} does not start with a numeric uid; with the egress proxy the workload must run as a numeric uid, because a name cannot be checked against the proxy uid {proxy_uid}"
    )]
    NotNumeric { user: String, proxy_uid: ProxyUid },
}
