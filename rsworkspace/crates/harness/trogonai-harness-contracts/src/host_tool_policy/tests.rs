use super::*;

#[test]
fn host_policy_defaults_are_serial_unknown_and_non_replayable() {
    let policy = HostToolExecutionPolicy::default();
    assert_eq!(policy.effect(), HostToolEffect::Unknown);
    assert_eq!(policy.concurrency(), HostToolConcurrency::Serial);
    assert_eq!(policy.replay(), HostToolReplayPolicy::Never);
}

#[test]
fn capacity_is_nonzero_and_bounded_and_writers_cannot_join_read_groups() {
    assert!(ToolConcurrencyCapacity::new(0).is_err());
    assert!(ToolConcurrencyCapacity::new(65).is_err());
    assert_eq!(ToolConcurrencyCapacity::new(64).unwrap().get(), 64);
    for effect in [HostToolEffect::Unknown, HostToolEffect::Write] {
        assert!(
            HostToolExecutionPolicy::new(
                effect,
                HostToolConcurrency::BoundedRead(ToolConcurrencyCapacity::default()),
                HostToolReplayPolicy::Never
            )
            .is_err()
        );
    }
}

#[test]
fn undeclared_concurrency_groups_only_repeatable_reads_at_the_host_default() {
    assert_eq!(
        HostToolConcurrency::host_default(HostToolEffect::ReadOnly, HostToolReplayPolicy::Idempotent),
        HostToolConcurrency::BoundedRead(ToolConcurrencyCapacity::default())
    );
    for (effect, replay) in [
        (HostToolEffect::ReadOnly, HostToolReplayPolicy::Never),
        (HostToolEffect::Unknown, HostToolReplayPolicy::Idempotent),
        (HostToolEffect::Write, HostToolReplayPolicy::Idempotent),
    ] {
        assert_eq!(
            HostToolConcurrency::host_default(effect, replay),
            HostToolConcurrency::Serial
        );
    }
}
