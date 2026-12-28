use super::*;
use std::num::NonZeroU64;
use trogon_peer_nats::PeerRpcClient;
use trogon_team_rpc::{ClaimedAssignment, WorkRpcClient};

pub(super) const PRIVATE: &str = "Review the payment retry after a timeout";

pub(super) struct Review {
    pub request_id: String,
    pub held: ClaimedAssignment,
    pub remy_work: WorkRpcClient,
}

pub(super) async fn claim(
    broker: &Broker,
    host: &Host,
    operator: &Operator,
    app: &Router,
    quinn: &PeerRpcClient,
    lead: &peer::EnrollResponse,
    reviewer: &peer::EnrollResponse,
) -> Result<Review> {
    let private = assignment(lead, reviewer, "claimed-1");
    let accepted = quinn.send(&private).await?;
    assert_eq!(quinn.send(&private).await?, accepted);
    host.reconcile(0).await?;
    let request_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing private request id"))?
        .to_owned();

    let verification = OfferWorkRequest {
        correlation_id: Some(request_id.clone()),
        ..offer()
    };
    let offered = send(app, operator, WORK, "OfferWork", &verification, StatusCode::OK).await?;
    assert_eq!(
        send(app, operator, WORK, "OfferWork", &verification, StatusCode::OK).await?,
        offered
    );

    let remy_work = broker.work("remy").await?;
    let claimed = trogon_team_rpc::claim_next_for_role(&remy_work, setup::project(), setup::team(), "reviewer", 3)
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing remy claim"))?;
    assert_eq!(claimed.holder_id.as_deref(), Some("remy"));
    assert_eq!(claimed.status.as_deref(), Some("claimed"));
    assert_eq!(claimed.fencing_token, Some(1));
    assert_eq!(claimed.revision, Some(2));
    assert_eq!(claimed.correlation_id.as_deref(), Some(request_id.as_str()));

    let held = ClaimedAssignment {
        task: GetWorkRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            task_id: verification.task_id.clone(),
        },
        revision: NonZeroU64::new(claimed.revision.ok_or_else(|| anyhow::anyhow!("missing revision"))?)
            .ok_or_else(|| anyhow::anyhow!("zero revision"))?,
        fencing_token: NonZeroU64::new(
            claimed
                .fencing_token
                .ok_or_else(|| anyhow::anyhow!("missing fencing token"))?,
        )
        .ok_or_else(|| anyhow::anyhow!("zero fencing token"))?,
    };
    assert!(
        trogon_team_rpc::claim_next_for_role(&remy_work, setup::project(), setup::team(), "reviewer", 3)
            .await?
            .is_none()
    );
    Ok(Review {
        request_id,
        held,
        remy_work,
    })
}
