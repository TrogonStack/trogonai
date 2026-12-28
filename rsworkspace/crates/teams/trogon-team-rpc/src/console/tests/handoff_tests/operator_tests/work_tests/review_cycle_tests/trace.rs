use super::*;
use crate::console::constants::REVIEW_CYCLE;

pub(super) async fn verify_incomplete(app: &Router, operator: &Operator) -> Result<()> {
    // The role request has committed, but the stopped lead cannot have
    // sent the revision. Do not return even the acknowledged prefix.
    let wire = send(app, operator, ACTIVITY, "", &query(), StatusCode::OK).await?;
    let page = GetActivityResponse::decode_from_slice(&wire)?;
    let review = page
        .entries
        .iter()
        .find(|row| row.requested_work.is_set())
        .and_then(|row| row.handoff_id.as_deref())
        .context("committed role request")?;
    let missing = read_trace(app, operator, review, StatusCode::NOT_FOUND).await?;
    for entry in page.entries {
        without_private(&missing, entry.handoff_id.as_deref().context("handoff ID")?);
    }
    Ok(())
}

pub(super) async fn read_trace(app: &Router, operator: &Operator, id: &str, expected: StatusCode) -> Result<Vec<u8>> {
    let query = GetReviewCycleRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        review_handoff_id: Some(id.to_owned()),
    };
    send(app, operator, REVIEW_CYCLE, "", &query, expected).await
}

pub(super) async fn verify_trace(
    app: &Router,
    operator: &Operator,
    setup: &Setup,
    ids: [&str; 6],
    activity: &GetActivityResponse,
) -> Result<Vec<u8>> {
    let [first, _, review, feedback, _, _] = ids;
    // An exclusive page ending before feedback cannot contain the whole cycle.
    let mut input = query();
    input.before_handoff_id = Some(feedback.to_owned());
    let earlier = send(app, operator, ACTIVITY, "", &input, StatusCode::OK).await?;
    let page = GetActivityResponse::decode_from_slice(&earlier)?;
    assert!(page.entries.len() < 6);
    assert!(
        page.entries
            .iter()
            .any(|entry| entry.handoff_id.as_deref() == Some(review))
    );
    assert!(
        page.entries
            .iter()
            .all(|entry| entry.handoff_id.as_deref() != Some(feedback))
    );

    let wire = read_trace(app, operator, review, StatusCode::OK).await?;
    let trace = GetReviewCycleResponse::decode_from_slice(&wire)?;
    assert_eq!(trace.entries.len(), 6);
    for (id, row) in ids.into_iter().zip(trace.entries) {
        assert_eq!(row.handoff_id.as_deref(), Some(id));
        assert!(activity.entries.contains(&row));
    }
    for key in [
        "cycle-review-",
        "cycle-revise-",
        "managed-reply-",
        "session-quinn",
        "session-sage",
        "session-remy",
    ] {
        without_private(&wire, key);
    }
    read_trace(app, operator, first, StatusCode::NOT_FOUND).await?;
    read_trace(app, operator, feedback, StatusCode::NOT_FOUND).await?;
    read_trace(app, operator, "", StatusCode::BAD_REQUEST).await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    let denied = read_trace(app, operator, review, StatusCode::FORBIDDEN).await?;
    for id in ids {
        without_private(&denied, id);
    }
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    Ok(wire)
}
