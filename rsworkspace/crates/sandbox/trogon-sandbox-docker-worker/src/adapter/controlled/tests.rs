use sandbox_command_supervisor::ProcessCapabilities;
use trogon_sandbox_providers::ContainerHardening;

use super::*;
use crate::adapter::constants::STRONG_LAUNCH_CAPABILITIES;

/// The Linux capability ABI bit of every name the worker's retained set may name. A name the table
/// does not know fails the sync test below, so the strong-launch mask cannot drift behind a change
/// to `ContainerHardening::RETAINED_CAPABILITIES`.
const CAPABILITY_BITS: [(&str, u64); 7] = [
    ("CHOWN", 1 << 0),
    ("DAC_OVERRIDE", 1 << 1),
    ("FOWNER", 1 << 3),
    ("FSETID", 1 << 4),
    ("KILL", 1 << 5),
    ("SETGID", 1 << 6),
    ("SETUID", 1 << 7),
];

/// Masks from real containers: the product's own drop-all baseline, a drop-all that retained
/// nothing, the engine default sets Docker and rootless Podman hand out without a drop, a
/// retained ptrace, a retained administration capability, and every capability at once.
const PRODUCT_BASELINE: u64 = 0xfb;
const DROPPED_EVERYTHING: u64 = 0;
const DOCKER_DEFAULT: u64 = 0x00000_a80425fb;
const ROOTLESS_PODMAN_DEFAULT: u64 = 0x00000_800405fb;
const SYS_PTRACE: u64 = 1 << 19;
const SYS_ADMIN: u64 = 1 << 21;
const EVERY_CAPABILITY: u64 = 0x1ff_ffff_ffff;

fn masks(effective: u64, permitted: u64, inheritable: u64, bounding: u64, ambient: u64) -> ProcessCapabilities {
    ProcessCapabilities {
        effective,
        permitted,
        inheritable,
        bounding,
        ambient,
    }
}

#[test]
fn strong_launch_capabilities_stay_the_worker_retained_set() {
    let retained: Vec<&str> = ContainerHardening::RETAINED_CAPABILITIES.to_vec();
    let mut expected = 0;
    for (name, bit) in CAPABILITY_BITS {
        assert!(
            retained.contains(&name),
            "strong-launch mask names {name}, which the worker no longer retains"
        );
        expected |= bit;
    }
    for name in &retained {
        assert!(
            CAPABILITY_BITS.iter().any(|(known, _)| known == name),
            "worker retains {name}, which the strong-launch mask does not cover"
        );
    }
    assert_eq!(STRONG_LAUNCH_CAPABILITIES, expected);
    assert_eq!(STRONG_LAUNCH_CAPABILITIES, PRODUCT_BASELINE);
}

#[test]
fn a_container_that_dropped_every_capability_or_kept_only_the_retained_set_supports_strong_launches() {
    for caps in [
        masks(
            DROPPED_EVERYTHING,
            DROPPED_EVERYTHING,
            DROPPED_EVERYTHING,
            DROPPED_EVERYTHING,
            DROPPED_EVERYTHING,
        ),
        masks(
            PRODUCT_BASELINE,
            PRODUCT_BASELINE,
            DROPPED_EVERYTHING,
            PRODUCT_BASELINE,
            DROPPED_EVERYTHING,
        ),
        // A launch that runs as a non-root user: its own masks are empty while the container's
        // ceiling stays the retained set.
        masks(
            DROPPED_EVERYTHING,
            DROPPED_EVERYTHING,
            DROPPED_EVERYTHING,
            PRODUCT_BASELINE,
            DROPPED_EVERYTHING,
        ),
    ] {
        assert!(strong_isolation_holds(&caps), "refused {caps:?}");
    }
}

#[test]
fn a_container_that_kept_or_added_a_capability_refuses_strong_launches() {
    // Kept: the default sets Docker and rootless Podman hand out when nothing was dropped.
    for engine_default in [DOCKER_DEFAULT, ROOTLESS_PODMAN_DEFAULT] {
        let caps = masks(
            engine_default,
            engine_default,
            DROPPED_EVERYTHING,
            engine_default,
            DROPPED_EVERYTHING,
        );
        assert!(
            !strong_isolation_holds(&caps),
            "accepted an undropped default set {caps:?}"
        );
    }
    // Added: ptrace, administration, everything, and an unknown high capability number.
    for added in [SYS_PTRACE, SYS_ADMIN, EVERY_CAPABILITY, 1 << 40] {
        let caps = masks(
            PRODUCT_BASELINE,
            PRODUCT_BASELINE,
            DROPPED_EVERYTHING,
            PRODUCT_BASELINE | added,
            DROPPED_EVERYTHING,
        );
        assert!(!strong_isolation_holds(&caps), "accepted added capability {added:#x}");
    }
    // Each mask is judged on its own: a capability outside the retained set in any of them refuses
    // the launch, whatever the other masks say. The inheritable set is separate from the bounding
    // set, so an out-of-policy inheritable bit refuses the launch on its own.
    for field in [
        masks(
            SYS_PTRACE,
            PRODUCT_BASELINE,
            DROPPED_EVERYTHING,
            PRODUCT_BASELINE,
            DROPPED_EVERYTHING,
        ),
        masks(
            PRODUCT_BASELINE,
            SYS_ADMIN,
            DROPPED_EVERYTHING,
            PRODUCT_BASELINE,
            DROPPED_EVERYTHING,
        ),
        masks(
            PRODUCT_BASELINE,
            PRODUCT_BASELINE,
            SYS_PTRACE,
            PRODUCT_BASELINE,
            DROPPED_EVERYTHING,
        ),
        masks(
            PRODUCT_BASELINE,
            PRODUCT_BASELINE,
            SYS_ADMIN,
            PRODUCT_BASELINE,
            DROPPED_EVERYTHING,
        ),
        masks(
            PRODUCT_BASELINE,
            PRODUCT_BASELINE,
            DROPPED_EVERYTHING,
            PRODUCT_BASELINE,
            SYS_PTRACE,
        ),
    ] {
        assert!(!strong_isolation_holds(&field), "accepted {field:?}");
    }
}

#[test]
fn a_missing_or_malformed_capability_report_is_never_a_launch() {
    let held = br#"{"effective":251,"permitted":251,"inheritable":0,"bounding":251,"ambient":0}"#;
    assert!(matches!(strong_isolation_evidence(held), Ok(StrongIsolation::Holds)));
    // A retained ptrace bit in any mask, inheritable included, refuses the launch without an error.
    for out_of_policy in [
        br#"{"effective":524539,"permitted":251,"inheritable":0,"bounding":251,"ambient":0}"#.as_slice(),
        br#"{"effective":251,"permitted":251,"inheritable":524288,"bounding":251,"ambient":0}"#.as_slice(),
    ] {
        assert!(matches!(
            strong_isolation_evidence(out_of_policy),
            Ok(StrongIsolation::Incompatible)
        ));
    }
    // A report that is missing, malformed, incomplete or carries unknown fields is a custody error,
    // so an unproven container never supports a cancellable launch.
    for report in [
        &b""[..],
        b" \t\n",
        br#"{"effective":251}"#,
        b"not json",
        br#"{"effective":251,"permitted":251,"inheritable":0,"bounding":251,"ambient":0,"extra":1}"#,
        br#"{"effective":"251","permitted":251,"inheritable":0,"bounding":251,"ambient":0}"#,
        br#"{"effective":251,"permitted":251,"bounding":251,"ambient":0}"#,
        b"null",
    ] {
        let refused = matches!(strong_isolation_evidence(report), Err(LeaseError::Backend { .. }));
        assert!(
            refused,
            "accepted capability report {:?}",
            String::from_utf8_lossy(report)
        );
    }
}

#[test]
fn explicitly_refused_capabilities_cover_the_reported_and_effective_forms() {
    for capability in [
        "ALL",
        "CAP_ALL",
        " SYS_ADMIN ",
        "cap_sys_ptrace",
        "SYS_PTRACE",
        "sys_admin",
    ] {
        assert!(incompatible_capability(capability), "accepted {capability:?}");
    }
    for capability in ["CHOWN", "CAP_CHOWN", "NET_RAW", "SETFCAP", "MKNOD", "SETPCAP", ""] {
        assert!(!incompatible_capability(capability), "refused {capability:?}");
    }
}
