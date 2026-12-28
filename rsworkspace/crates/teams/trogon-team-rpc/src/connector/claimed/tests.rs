use super::*;
use trogonai_proto::teams::{ProjectId, TeamId};

fn assignment() -> ClaimedAssignment {
    ClaimedAssignment {
        task: GetWorkRequest {
            project_id: ProjectId { value: "shop".into() }.into(),
            team_id: TeamId {
                value: Some("checkout".into()),
            }
            .into(),
            task_id: Some("task".into()),
        },
        revision: NonZeroU64::MIN,
        fencing_token: NonZeroU64::MIN,
    }
}

fn held() -> WorkView {
    WorkView {
        task_id: Some("task".into()),
        revision: Some(1),
        status: Some("claimed".into()),
        correlation_id: Some("request".into()),
        holder_id: Some("remy".into()),
        fencing_token: Some(1),
        claim_expires_at_ms: Some(101),
        ..Default::default()
    }
}

#[test]
fn only_a_current_matching_claim_can_prompt() -> Result<()> {
    let claim = assignment();
    assert_eq!(claim.verify(&held(), "remy", 100)?.as_str(), "request");
    assert!(claim.verify(&held(), "quinn", 100).is_err());
    assert!(claim.verify(&held(), "remy", 101).is_err());
    for view in [
        WorkView {
            claim_expires_at_ms: None,
            ..held()
        },
        WorkView {
            revision: Some(2),
            ..held()
        },
        WorkView {
            fencing_token: Some(2),
            ..held()
        },
        WorkView {
            status: Some("cancelled".into()),
            ..held()
        },
        WorkView {
            task_id: Some("other".into()),
            ..held()
        },
        WorkView {
            correlation_id: Some("bad id".into()),
            ..held()
        },
    ] {
        assert!(claim.verify(&view, "remy", 100).is_err());
    }
    Ok(())
}

#[test]
fn replay_requires_the_same_correlation_and_reply_evidence() -> Result<()> {
    let claim = assignment();
    let mut done = WorkView {
        status: Some("completed".into()),
        revision: Some(2),
        claim_expires_at_ms: None,
        result_id: Some("reply".into()),
        result_evidence_ref: Some("reply".into()),
        result_correlation_id: Some("request".into()),
        ..held()
    };
    assert_eq!(claim.verify(&done, "remy", 200)?.as_str(), "request");
    done.result_correlation_id = Some("different".into());
    assert!(claim.verify(&done, "remy", 200).is_err());
    done.result_correlation_id = done.correlation_id.clone();
    done.result_evidence_ref = Some("different".into());
    assert!(claim.verify(&done, "remy", 200).is_err());
    Ok(())
}
