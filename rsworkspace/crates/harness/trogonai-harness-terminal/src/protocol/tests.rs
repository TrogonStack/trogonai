use super::*;

fn hello(
    minimum: u16,
    current: u16,
    capabilities: ProtocolCapabilities,
    required: ProtocolCapabilities,
) -> ProtocolHello {
    ProtocolHello::new(
        ProtocolRange::new(NonZeroU16::new(minimum).expect("a revision past zero"), current)
            .expect("a range that runs forward"),
        capabilities,
        required,
    )
    .expect("a greeting that can do what it requires")
}

#[test]
fn a_greeting_cannot_require_what_it_does_not_claim() {
    assert_eq!(
        ProtocolHello::new(
            ProtocolRange::LOCAL,
            ProtocolCapabilities::default(),
            ProtocolCapabilities::TMUX_RECOVERY,
        ),
        Err(InvalidProtocolHelloError::RequiredCapabilityNotClaimed),
    );
}

#[test]
fn a_greeting_cannot_require_what_nobody_here_knows() {
    assert_eq!(
        ProtocolHello::new(
            ProtocolRange::LOCAL,
            ProtocolCapabilities::from_bits(1 << 40),
            ProtocolCapabilities::from_bits(1 << 40),
        ),
        Err(InvalidProtocolHelloError::UnknownRequiredCapability),
    );
}

#[test]
fn a_range_runs_from_the_oldest_revision_to_the_newest() {
    assert_eq!(
        ProtocolRange::new(NonZeroU16::new(6).expect("a revision"), 5),
        Err(InvalidProtocolRangeError),
    );
    assert_eq!(ProtocolRange::LOCAL.minimum(), PREVIOUS_PROTOCOL_REVISION);
    assert_eq!(ProtocolRange::LOCAL.current(), CURRENT_PROTOCOL_REVISION);
}

#[test]
fn two_peers_agree_on_the_newest_revision_they_both_speak() {
    let client = hello(1, 5, ProtocolCapabilities::KNOWN, ProtocolCapabilities::default());
    let host = hello(1, 4, ProtocolCapabilities::KNOWN, ProtocolCapabilities::default());
    assert_eq!(
        client.negotiate(host),
        Negotiation::Compatible(NegotiatedProtocol {
            revision: 4,
            capabilities: ProtocolCapabilities::KNOWN,
        }),
    );
}

#[test]
fn two_peers_agree_on_only_what_they_both_claim() {
    let client = hello(
        1,
        5,
        ProtocolCapabilities::TMUX_RECOVERY.with(ProtocolCapabilities::SCREEN_CHECKPOINTS),
        ProtocolCapabilities::default(),
    );
    let host = hello(
        1,
        5,
        ProtocolCapabilities::SCREEN_CHECKPOINTS.with(ProtocolCapabilities::from_bits(1 << 40)),
        ProtocolCapabilities::default(),
    );
    assert_eq!(
        client.negotiate(host),
        Negotiation::Compatible(NegotiatedProtocol {
            revision: 5,
            capabilities: ProtocolCapabilities::SCREEN_CHECKPOINTS,
        }),
    );
}

#[test]
fn peers_with_no_revision_in_common_do_not_agree() {
    let client = hello(5, 5, ProtocolCapabilities::default(), ProtocolCapabilities::default());
    let host = hello(1, 4, ProtocolCapabilities::default(), ProtocolCapabilities::default());
    let Negotiation::Incompatible(incompatibility) = client.negotiate(host) else {
        panic!("peers with no shared revision cannot agree");
    };
    assert_eq!(incompatibility.reason, IncompatibilityReason::RevisionMismatch);
}

#[test]
fn a_peer_that_needs_what_the_other_cannot_do_does_not_agree() {
    let client = hello(
        1,
        5,
        ProtocolCapabilities::TMUX_RECOVERY,
        ProtocolCapabilities::TMUX_RECOVERY,
    );
    let host = hello(1, 5, ProtocolCapabilities::default(), ProtocolCapabilities::default());
    let Negotiation::Incompatible(incompatibility) = client.negotiate(host) else {
        panic!("a peer that needs what the other cannot do cannot agree");
    };
    assert_eq!(incompatibility.reason, IncompatibilityReason::RequiredCapabilityMissing);
    assert_eq!(
        incompatibility.missing_capabilities,
        ProtocolCapabilities::TMUX_RECOVERY
    );
}

#[test]
fn a_peer_claiming_a_capability_nobody_here_knows_claims_nothing_extra() {
    let claimed = ProtocolCapabilities::from_bits(ProtocolCapabilities::TMUX_RECOVERY.bits() | 1 << 40);
    assert!(claimed.holds(ProtocolCapabilities::TMUX_RECOVERY));
    assert_eq!(claimed.known_only(), ProtocolCapabilities::TMUX_RECOVERY);
}

#[test]
fn nothing_is_claimed_by_default() {
    let none = ProtocolCapabilities::default();
    assert!(!none.holds(ProtocolCapabilities::SCREEN_CHECKPOINTS));
    assert!(
        none.with(ProtocolCapabilities::SCREEN_CHECKPOINTS)
            .holds(ProtocolCapabilities::SCREEN_CHECKPOINTS)
    );
}

#[test]
fn the_known_word_is_every_named_capability() {
    for capability in [
        ProtocolCapabilities::AUTHORITY_GENERATIONS,
        ProtocolCapabilities::SCREEN_CHECKPOINTS,
        ProtocolCapabilities::TMUX_RECOVERY,
        ProtocolCapabilities::PATH_OUTSIDE_WORKSPACE_ERROR,
        ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS,
    ] {
        assert!(ProtocolCapabilities::KNOWN.holds(capability));
    }
}

#[test]
fn the_wire_values_match_the_upstream_protocol() {
    assert_eq!((ProtocolRange::LOCAL.minimum(), ProtocolRange::LOCAL.current()), (4, 5));
    assert_eq!(
        [
            ProtocolCapabilities::AUTHORITY_GENERATIONS.bits(),
            ProtocolCapabilities::SCREEN_CHECKPOINTS.bits(),
            ProtocolCapabilities::TMUX_RECOVERY.bits(),
            ProtocolCapabilities::PATH_OUTSIDE_WORKSPACE_ERROR.bits(),
            ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS.bits(),
            ProtocolCapabilities::KNOWN.bits(),
        ],
        [1, 2, 4, 8, 16, 31]
    );
}
