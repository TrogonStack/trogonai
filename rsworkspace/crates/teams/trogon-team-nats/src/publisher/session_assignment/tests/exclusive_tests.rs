use super::*;
use crate::ExclusiveSessionRevisions;

#[tokio::test]
async fn check_exclusive_at_requires_original_live_records_without_writing() -> TestResult {
    let fixture = open_fixture().await?;
    let assignments = &fixture.assignments;
    let sessions = &fixture.sessions;
    let (plan, broker, launch, mapping) = (plan(), broker()?, launch()?, runtime());
    let check = async |runtime: &TrustedTeamSessionRuntime, revisions| {
        sessions
            .check_exclusive_at(&plan, &broker, &launch, assignments, runtime, revisions)
            .await
    };
    let assignment = assignments
        .create_exclusive(&plan, &broker, &launch, &mapping, EXPIRES_AT_MS)
        .await?;
    let receipt = sessions
        .publish_assigned_at(&plan, &broker, &launch, assignments, assignment)
        .await?;
    let pins = ExclusiveSessionRevisions {
        assignment: assignment.try_into()?,
        binding: receipt.binding_revision().try_into()?,
    };
    check(&mapping, pins).await?;
    let mut wrong = mapping.clone();
    wrong.installation_id = "different".into();
    assert_eq!(check(&wrong, pins).await, Err(TeamServiceError::Denied));
    let stale = ExclusiveSessionRevisions {
        assignment: (assignment + 1).try_into()?,
        ..pins
    };
    assert_eq!(check(&mapping, stale).await, Err(TeamServiceError::Conflict));

    let binding_key = crate::publisher::binding_key("demo", "caller-quinn");
    let binding = fixture
        .session_bucket
        .entry(&binding_key)
        .await?
        .ok_or("missing binding")?;
    assert_eq!(binding.revision, pins.binding.get());
    assert_eq!(
        fixture
            .assignment_bucket
            .entry(key())
            .await?
            .ok_or("missing assignment")?
            .revision,
        assignment
    );
    sessions.revoke_assigned(&receipt).await?;
    assert_eq!(check(&mapping, pins).await, Err(TeamServiceError::Denied));
    let replacement = fixture.session_bucket.put(&binding_key, binding.value).await?;
    assert_ne!(replacement, binding.revision);
    assert_eq!(check(&mapping, pins).await, Err(TeamServiceError::Denied));
    let replaced = ExclusiveSessionRevisions {
        binding: replacement.try_into()?,
        ..pins
    };
    check(&mapping, replaced).await?;
    assignments
        .revoke(&plan, &broker, &launch, &mapping, assignment)
        .await?;
    assert_eq!(check(&mapping, replaced).await, Err(TeamServiceError::Denied));
    Ok(())
}

#[tokio::test]
async fn check_exclusive_at_refuses_nonexclusive_and_expired_inventory() -> TestResult {
    let fixture = open_fixture().await?;
    let assignments = &fixture.assignments;
    let (plan, broker, launch, mapping) = (plan(), broker()?, launch()?, runtime());
    let assignment = assignments
        .create(&plan, &broker, &launch, &mapping, EXPIRES_AT_MS)
        .await?;
    let receipt = fixture
        .sessions
        .publish_assigned(&plan, &broker, &launch, assignments)
        .await?;
    let pins = ExclusiveSessionRevisions {
        assignment: assignment.try_into()?,
        binding: receipt.binding_revision().try_into()?,
    };
    let check = async |pins| {
        fixture
            .sessions
            .check_exclusive_at(&plan, &broker, &launch, assignments, &mapping, pins)
            .await
    };
    assert_eq!(check(pins).await, Err(TeamServiceError::Denied));
    let expired =
        super::super::SessionAssignmentRecord::from_verified(&plan, &broker, &launch, &mapping, 1)?.into_exclusive();
    let revision = fixture.assignment_bucket.put(key(), expired.encode()?.into()).await?;
    assert_eq!(
        check(ExclusiveSessionRevisions {
            assignment: revision.try_into()?,
            ..pins
        })
        .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}
