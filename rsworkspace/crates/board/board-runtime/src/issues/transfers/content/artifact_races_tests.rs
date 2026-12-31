use anyhow::Result;
use board_domain::artifact::{
    ArtifactCommand, ArtifactError, ArtifactKind, ArtifactRequest, NewArtifact,
    task_outputs::{SaveTaskOutputs, SaveTaskOutputsError},
};
use tokio::sync::Barrier;
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit, DecisionError};

use crate::{Family, Store, test_support::Server};

#[tokio::test]
async fn artifact_edits_and_task_outputs_cannot_land_after_a_source_fence() -> Result<()> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let board = "brd_01jd0000000000000000000060";
    for (issue, outputs) in [
        ("iss_01jd0000000000000000000060", false),
        ("iss_01jd0000000000000000000061", true),
    ] {
        let adapter = store.aggregate(board, Family::Artifacts)?;
        let stream = format!("artifacts-{issue}");
        let value = NewArtifact {
            kind: ArtifactKind::Generic,
            name: "plan".into(),
            body: "body".into(),
        };
        let barrier = Barrier::new(2);
        let fence = async {
            barrier.wait().await;
            store.transfer_artifact_fence(board, issue, "owner", false).await
        };
        let write = async {
            barrier.wait().await;
            if outputs {
                let cmd = SaveTaskOutputs {
                    stream_id: stream.clone(),
                    issue_id: issue.into(),
                    task_id: "task".into(),
                    epoch: 1,
                    actor: "actor".into(),
                    now_ms: 1,
                    outputs: vec![("art_00000000000000000000000001".into(), value)],
                };
                match CommandExecution::new(&adapter, &cmd)
                    .with_conflict_retry(ConflictRetryLimit::try_new(16)?)
                    .execute()
                    .await
                {
                    Ok(_) => Ok(true),
                    Err(CommandError::Decision(DecisionError::Rejected(SaveTaskOutputsError::Artifact(
                        ArtifactError::TransferFenceConflict,
                    )))) => Ok(false),
                    Err(error) => Err(anyhow::Error::from(error)),
                }
            } else {
                let cmd = ArtifactCommand {
                    stream_id: stream.clone(),
                    issue_id: issue.into(),
                    new_id: "art_00000000000000000000000001".into(),
                    actor: "actor".into(),
                    now_ms: 1,
                    request: ArtifactRequest::Create(value),
                    receipt: None,
                };
                match CommandExecution::new(&adapter, &cmd)
                    .with_conflict_retry(ConflictRetryLimit::try_new(16)?)
                    .execute()
                    .await
                {
                    Ok(_) => Ok(true),
                    Err(CommandError::Decision(DecisionError::Rejected(ArtifactError::TransferFenceConflict))) => {
                        Ok(false)
                    }
                    Err(error) => Err(anyhow::Error::from(error)),
                }
            }
        };
        let (acquired, wrote) = tokio::join!(fence, write);
        acquired?;
        let wrote = wrote?;
        let subject = format!("trogonai.board.v1.events.{board}.artifacts.{stream}");
        let last = store.stream().get_last_raw_message_by_subject(&subject).await?;
        assert_eq!(
            last.headers
                .get(trogon_decider_nats::TROGON_EVENT_TYPE)
                .unwrap()
                .as_str(),
            "trogonai.board.artifacts.v1.ArtifactTransferFenced"
        );
        assert_eq!(
            wrote,
            store
                .stream()
                .get_first_raw_message_by_subject(&subject, 1)
                .await?
                .sequence
                < last.sequence
        );
        store.transfer_artifact_fence(board, issue, "owner", false).await?;
        assert_eq!(
            store.stream().get_last_raw_message_by_subject(&subject).await?.sequence,
            last.sequence
        );
        let error = store
            .transfer_artifact_fence(board, issue, "other", true)
            .await
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<ArtifactError>(),
            Some(ArtifactError::TransferFenceConflict)
        ));
        store.transfer_artifact_fence(board, issue, "owner", true).await?;
        store.transfer_artifact_fence(board, issue, "other", false).await?;
    }
    Ok(())
}
