use std::net::IpAddr;

use trogon_sandbox_contract::{Host, NetworkPolicy, Port};
use trogon_sandbox_protocol::{domain_only_allows_requires_termination, tls_exemptions_name_host};

use super::TlsInterceptContext;
use crate::host_kind::{HostClassification, HostKind};
use crate::policy::address_allowed_exactly;
use crate::resolve::VettingResolver;

/// What the operator's interception settings say about an admitted flow.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum Interception {
    /// Whatever the rules, secrets and options already decide.
    Default,
    /// Relay without terminating, whatever else would terminate.
    Exempt,
    /// Terminate even where the rules would relay, so the request's `Host`
    /// is checked: the allow rests on the name alone.
    Required,
}

/// How an admitted flow is carried given the operator's interception
/// settings. Runs after normal destination admission and the name binding
/// check, so nothing here can admit a flow, only change how it is carried.
pub(crate) async fn interception_for(
    policy: &NetworkPolicy,
    tls_intercept: &TlsInterceptContext,
    resolver: &VettingResolver,
    sni: Option<&str>,
    dest_ip: IpAddr,
    dest_port: u16,
    rests_on_sni: bool,
) -> Interception {
    if exempt_from_interception(tls_intercept, resolver, sni, dest_ip, dest_port).await {
        return Interception::Exempt;
    }
    if names_alone_carry_the_allow(tls_intercept, policy, rests_on_sni, dest_ip, dest_port) {
        return Interception::Required;
    }
    Interception::Default
}

/// Whether the allow rests on the presented name alone, no address rule backs
/// it, and the operator requires such flows to be terminated.
pub(super) fn names_alone_carry_the_allow(
    tls_intercept: &TlsInterceptContext,
    policy: &NetworkPolicy,
    rests_on_sni: bool,
    dest_ip: IpAddr,
    dest_port: u16,
) -> bool {
    domain_only_allows_requires_termination(tls_intercept.network_options.domain_only_allows)
        && rests_on_sni
        && !address_allowed_exactly(policy, dest_ip, dest_port)
}

/// Whether the operator's exemption list relays this flow untouched. An
/// address exemption covers the destination whether or not the client sent a
/// name. A hostname exemption applies only when the proxy's own lookup of the
/// presented name, made now, binds it to the destination; otherwise the flow
/// is carried as if there were no exemption, so an unbound name cannot buy an
/// uninspected tunnel.
pub(super) async fn exempt_from_interception(
    tls_intercept: &TlsInterceptContext,
    resolver: &VettingResolver,
    sni: Option<&str>,
    dest_ip: IpAddr,
    dest_port: u16,
) -> bool {
    let exemptions = &tls_intercept.network_options.tls_interception_exemptions;
    if exemptions.is_empty() {
        return false;
    }
    if crate::policy::addresses_contain(exemptions.addresses(), dest_ip) {
        return true;
    }
    let (Some(Ok(name)), Ok(port)) = (sni.map(Host::new), Port::new(dest_port)) else {
        return false;
    };
    matches!(name.kind(), HostKind::Domain(_))
        && tls_exemptions_name_host(exemptions, &name, dest_port)
        && resolver.confirm_binding(&name, port, dest_ip).await.is_ok()
}
