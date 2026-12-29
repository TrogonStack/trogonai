use super::*;

#[test]
fn lease_must_allow_observation_before_expiry() {
    assert_eq!(
        AgentRevisionSourceLimits {
            observe_interval: MAX_REVISION_SOURCE_LEASE_TTL,
            ..AgentRevisionSourceLimits::default()
        }
        .validated(),
        Err(PlanError::Limit)
    );
}

#[test]
fn zero_or_oversized_limits_are_rejected() {
    assert_eq!(
        AgentRevisionSourceLimits {
            read_timeout: Duration::ZERO,
            ..AgentRevisionSourceLimits::default()
        }
        .validated(),
        Err(PlanError::Limit)
    );
    assert_eq!(
        AgentRevisionSourceLimits {
            max_lease_ttl: MAX_REVISION_SOURCE_LEASE_TTL + Duration::from_secs(1),
            ..AgentRevisionSourceLimits::default()
        }
        .validated(),
        Err(PlanError::Limit)
    );
    assert_eq!(
        AgentRevisionSourceLimits {
            read_timeout: Duration::from_secs(2),
            max_lease_ttl: Duration::from_secs(1),
            ..AgentRevisionSourceLimits::default()
        }
        .validated(),
        Err(PlanError::Limit)
    );
    assert_eq!(
        AgentRevisionSourceLimits {
            observe_interval: Duration::from_secs(2),
            max_lease_ttl: Duration::from_secs(1),
            ..AgentRevisionSourceLimits::default()
        }
        .validated(),
        Err(PlanError::Limit)
    );
}
