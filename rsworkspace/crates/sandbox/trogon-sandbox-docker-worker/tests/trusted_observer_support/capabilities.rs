use std::collections::BTreeSet;

use anyhow::Context;
use bollard::models::HostConfig;

pub(super) fn capability_set(values: &[String]) -> BTreeSet<String> {
    values
        .iter()
        .map(|value| value.trim().to_ascii_uppercase().trim_start_matches("CAP_").to_owned())
        .collect()
}

const ROOTLESS_DEFAULT_CAPABILITIES: [&str; 11] = [
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "FSETID",
    "KILL",
    "NET_BIND_SERVICE",
    "SETFCAP",
    "SETGID",
    "SETPCAP",
    "SETUID",
    "SYS_CHROOT",
];
const STANDARD_DEFAULT_CAPABILITIES: [&str; 14] = [
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "FSETID",
    "KILL",
    "NET_BIND_SERVICE",
    "NET_RAW",
    "SETFCAP",
    "SETGID",
    "SETPCAP",
    "SETUID",
    "SYS_CHROOT",
    "MKNOD",
    "AUDIT_WRITE",
];

pub(super) const PRIVILEGED_EXEC_CAPABILITY_MASK: u64 = (1u64 << 41) - 1;

/// The observer container init must hold no capabilities; the privileged probe exec must hold exactly every Linux
/// capability bit (0..=40), so an unexpected extra or missing bit is refused.
pub(super) fn probe_capability_masks_hold(probe: u64, observer_init: u64) -> bool {
    probe == PRIVILEGED_EXEC_CAPABILITY_MASK && observer_init == 0
}

/// Accepts both the Docker representation (`CapDrop: [ALL]`, `CapAdd: retained`) and Podman's normalization of it
/// (`CapDrop: default - effective`, `CapAdd: effective - default`). The normalized form must derive exactly
/// `retained`: a missing retained add or an extra default capability is rejected.
pub(super) fn capability_profile_holds(host: &HostConfig, retained: &BTreeSet<String>) -> bool {
    let dropped = capability_set(host.cap_drop.as_deref().unwrap_or_default());
    let added = capability_set(host.cap_add.as_deref().unwrap_or_default());
    if dropped.contains("ALL") {
        return dropped.len() == 1 && added == *retained;
    }
    let standard: BTreeSet<String> = STANDARD_DEFAULT_CAPABILITIES
        .iter()
        .map(|cap| (*cap).to_owned())
        .collect();
    let rootless: BTreeSet<String> = ROOTLESS_DEFAULT_CAPABILITIES
        .iter()
        .map(|cap| (*cap).to_owned())
        .collect();
    [&rootless, &standard]
        .into_iter()
        .any(|default| normalized_profile_matches(&dropped, &added, default, retained))
}

fn normalized_profile_matches(
    dropped: &BTreeSet<String>,
    added: &BTreeSet<String>,
    default: &BTreeSet<String>,
    retained: &BTreeSet<String>,
) -> bool {
    if !dropped.is_subset(default)
        || !added.is_subset(retained)
        || !dropped.is_disjoint(added)
        || !added.is_disjoint(default)
    {
        return false;
    }
    let effective: BTreeSet<String> = default
        .difference(dropped)
        .cloned()
        .chain(added.iter().cloned())
        .collect();
    effective == *retained
}

fn capability_bit(name: &str) -> Option<u32> {
    Some(match name {
        "CHOWN" => 0,
        "DAC_OVERRIDE" => 1,
        "DAC_READ_SEARCH" => 2,
        "FOWNER" => 3,
        "FSETID" => 4,
        "KILL" => 5,
        "SETGID" => 6,
        "SETUID" => 7,
        "SETPCAP" => 8,
        "LINUX_IMMUTABLE" => 9,
        "NET_BIND_SERVICE" => 10,
        "NET_BROADCAST" => 11,
        "NET_ADMIN" => 12,
        "NET_RAW" => 13,
        "IPC_LOCK" => 14,
        "IPC_OWNER" => 15,
        "SYS_MODULE" => 16,
        "SYS_RAWIO" => 17,
        "SYS_CHROOT" => 18,
        "SYS_PTRACE" => 19,
        "SYS_PACCT" => 20,
        "SYS_ADMIN" => 21,
        "SYS_BOOT" => 22,
        "SYS_NICE" => 23,
        "SYS_RESOURCE" => 24,
        "SYS_TIME" => 25,
        "SYS_TTY_CONFIG" => 26,
        "MKNOD" => 27,
        "LEASE" => 28,
        "AUDIT_WRITE" => 29,
        "AUDIT_CONTROL" => 30,
        "SETFCAP" => 31,
        "MAC_OVERRIDE" => 32,
        "MAC_ADMIN" => 33,
        "SYSLOG" => 34,
        "WAKE_ALARM" => 35,
        "BLOCK_SUSPEND" => 36,
        "AUDIT_READ" => 37,
        "PERFMON" => 38,
        "BPF" => 39,
        "CHECKPOINT_RESTORE" => 40,
        _ => return None,
    })
}

pub(super) fn capability_mask(capabilities: &BTreeSet<String>) -> anyhow::Result<u64> {
    capabilities.iter().try_fold(0u64, |mask, capability| {
        let bit = capability_bit(capability)
            .with_context(|| format!("observer retained capability {capability} has no Linux ABI bit"))?;
        Ok(mask | (1u64 << bit))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn host(cap_drop: &[&str], cap_add: &[&str]) -> HostConfig {
        HostConfig {
            cap_drop: Some(cap_drop.iter().map(|value| (*value).to_owned()).collect()),
            cap_add: Some(cap_add.iter().map(|value| (*value).to_owned()).collect()),
            ..Default::default()
        }
    }

    #[test]
    fn normalized_profile_rejects_missing_retained_add_and_extra_default() {
        let retained = set(&["CHOWN", "NET_RAW"]);
        let dropped: Vec<&str> = ROOTLESS_DEFAULT_CAPABILITIES
            .into_iter()
            .filter(|cap| *cap != "CHOWN")
            .collect();
        assert!(!capability_profile_holds(&host(&dropped, &[]), &retained));
        assert!(capability_profile_holds(&host(&dropped, &["NET_RAW"]), &retained));
        let extra = set(&["CHOWN"]);
        let dropped: Vec<&str> = ROOTLESS_DEFAULT_CAPABILITIES
            .into_iter()
            .filter(|cap| *cap != "CHOWN" && *cap != "DAC_OVERRIDE")
            .collect();
        assert!(!capability_profile_holds(&host(&dropped, &[]), &extra));
    }

    #[test]
    fn probe_capability_masks_reject_unexpected_extra_and_missing_bits() {
        assert!(probe_capability_masks_hold(PRIVILEGED_EXEC_CAPABILITY_MASK, 0));
        assert!(!probe_capability_masks_hold(
            PRIVILEGED_EXEC_CAPABILITY_MASK | (1u64 << 41),
            0
        ));
        assert!(!probe_capability_masks_hold(
            PRIVILEGED_EXEC_CAPABILITY_MASK & !(1u64 << 19),
            0
        ));
        assert!(!probe_capability_masks_hold(PRIVILEGED_EXEC_CAPABILITY_MASK, 1));
    }
}
