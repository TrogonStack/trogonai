use super::*;

#[test]
fn confirmed_and_refused_lifecycle_replies_are_not_pending() -> anyhow::Result<()> {
    let lease = LeaseId::new("lease-celesto");
    let confirmed = transition_reply(
        Ok(()),
        &lease,
        || SandboxFreezeResponse::Done,
        SandboxFreezeResponse::Denied,
    )?
    .ok_or_else(|| anyhow::anyhow!("confirmed transition should answer"))?;
    assert_eq!(
        serde_json::from_slice::<SandboxFreezeResponse>(&confirmed)?,
        SandboxFreezeResponse::Done
    );

    let refused = transition_reply(
        Err(ProviderError::Rejected("definitely not accepted")),
        &lease,
        || SandboxFreezeResponse::Done,
        SandboxFreezeResponse::Denied,
    )?
    .ok_or_else(|| anyhow::anyhow!("definite refusal should answer"))?;
    assert!(matches!(
        serde_json::from_slice::<SandboxFreezeResponse>(&refused)?,
        SandboxFreezeResponse::Denied(LeaseError::InvalidSpec { .. })
    ));
    Ok(())
}

#[test]
fn an_accepted_but_unconfirmed_lifecycle_transition_gets_no_reply() -> anyhow::Result<()> {
    let lease = LeaseId::new("lease-celesto");
    let pending = transition_reply(
        Err(ProviderError::TransitionUnconfirmed),
        &lease,
        || SandboxFreezeResponse::Done,
        SandboxFreezeResponse::Denied,
    )?;
    assert!(pending.is_none());
    Ok(())
}
