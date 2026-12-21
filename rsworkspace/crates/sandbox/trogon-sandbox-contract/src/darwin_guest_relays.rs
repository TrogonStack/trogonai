use std::net::SocketAddrV4;

use crate::constants::{DARWIN_GIT_FETCH_ENDPOINT, DARWIN_GIT_PUSH_ENDPOINT, DARWIN_MODEL_RELAY_ENDPOINT};
use crate::{GuestArchitecture, GuestExecutionMode, GuestOs, LeaseRequest, NetworkPolicy, ProviderKind};

/// Exact guest-visible relay ports requested by a native Darwin lease.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Default)]
pub struct DarwinGuestRelays {
    pub model: bool,
    pub git_fetch: bool,
    pub git_push: bool,
}

impl DarwinGuestRelays {
    pub fn requested_by(request: &LeaseRequest) -> Option<Self> {
        if request.provider_pref != [ProviderKind::DarwinVm]
            || !request.spec.platform().guest.is_some_and(|guest| {
                guest.os == GuestOs::Darwin
                    && guest.architecture == GuestArchitecture::Arm64
                    && guest.execution_mode == Some(GuestExecutionMode::Native)
            })
        {
            return None;
        }
        Self::from_policy(request.spec.network_policy()?)
    }

    pub fn from_policy(policy: &NetworkPolicy) -> Option<Self> {
        let NetworkPolicy::UserDefined {
            rules,
            allow_ranges,
            deny_ranges,
            denied_domains,
            opaque_tunnels,
            request_rules,
        } = policy
        else {
            return None;
        };
        if !rules.is_empty()
            || !deny_ranges.is_empty()
            || !denied_domains.is_empty()
            || !opaque_tunnels.is_allow()
            || !request_rules.is_empty()
            || allow_ranges.is_empty()
        {
            return None;
        }
        let mut relays = Self::default();
        for range in allow_ranges {
            let std::net::IpAddr::V4(ip) = range.cidr().address() else {
                return None;
            };
            if range.cidr().prefix_len() != 32 {
                return None;
            }
            let endpoint = SocketAddrV4::new(ip, range.port()?.get());
            let flag = match endpoint {
                value if value == DARWIN_MODEL_RELAY_ENDPOINT => &mut relays.model,
                value if value == DARWIN_GIT_FETCH_ENDPOINT => &mut relays.git_fetch,
                value if value == DARWIN_GIT_PUSH_ENDPOINT => &mut relays.git_push,
                _ => return None,
            };
            if std::mem::replace(flag, true) {
                return None;
            }
        }
        Some(relays)
    }

    pub fn wants_git(self) -> bool {
        self.git_fetch || self.git_push
    }
}
