//! A signed administrator revokes access while a packaged Peer has pending work.
use super::super::super::denied;
use super::*;
use crate::console::constants::{ADD_MEMBER, GET_TEAM, REMOVE_MEMBER};
use buffa::MessageField;

const PRIVATE: &str = "Review the payment retry after a timeout";

impl RunningHost {
    async fn team(&self, issuer: &Issuer) -> Result<GetTeamResponse> {
        let request = GetTeamRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
        };
        let body = self.post(issuer, GET_TEAM, request, StatusCode::OK).await?;
        Ok(GetTeamResponse::decode_from_slice(&body)?)
    }
}

#[tokio::test]
#[ignore = "Bazel supplies the packaged Team host and Peer"]
async fn packaged_host_signed_remove_denies_paused_member_and_rejects_stale_remove_after_rejoin() -> Result<()> {
    let broker = Broker::start().await?;
    let host_command = || -> Result<Command> {
        let mut command = broker.host_process()?.ok_or_else(|| anyhow!("missing packaged host"))?;
        command.arg("--manage-team-membership");
        Ok(command)
    };
    let worker = |name| {
        broker
            .peer_process(name)?
            .ok_or_else(|| anyhow!("missing packaged peer"))
    };
    let issuer = Issuer::start(&setup::project().value).await?;
    let setup = Setup::new(jetstream::new(broker.service().await?)).await?;
    setup
        .roles
        .put(&issuer.membership_key(), ProjectRole::Administrator.as_str().into())
        .await?;
    let mut host = RunningHost::start(host_command()?, &setup, &issuer).await?;

    let remy = broker.rpc("remy").await?;
    let remy_peer = remy.enroll(&enrollment("remy", "one")).await?;
    let reviewer = remy_peer
        .peer_id
        .clone()
        .ok_or_else(|| anyhow!("missing remy peer id"))?;

    let mut sender = worker("quinn")?;
    sender.args(["send", "--to", &reviewer, "--request-id", "membership-pause"]);
    let id = packaged_tests::invoke(sender, Some(PRIVATE)).await?;
    assert!(!id.is_empty());

    let pending = host.activity(&issuer).await?;
    ensure!(
        !String::from_utf8_lossy(&pending.encode_to_vec()).contains(PRIVATE),
        "operator received private text"
    );
    assert_eq!(pending.entries.len(), 1);
    assert_eq!(pending.entries[0].handoff_id.as_deref(), Some(id.as_str()));
    host.control(&issuer, &id, "pause", 1).await?;
    let paused = host.activity(&issuer).await?;
    assert_eq!(paused.entries[0].status.as_deref(), Some("paused"));

    host.process.kill().await?;
    host = RunningHost::start(host_command()?, &setup, &issuer).await?;
    let paused = host.activity(&issuer).await?;
    assert_eq!(paused.entries.len(), 1);
    assert_eq!(paused.entries[0].handoff_id.as_deref(), Some(id.as_str()));
    assert_eq!(paused.entries[0].status.as_deref(), Some("paused"));
    ensure!(
        !String::from_utf8_lossy(&paused.encode_to_vec()).contains(PRIVATE),
        "operator received private text"
    );

    let quinn = broker.rpc("quinn").await?;
    let sender = quinn.enroll(&enrollment("quinn", "sender")).await?;
    let remove = RemoveMemberRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        expected_revision: Some(3),
        agent_id: MessageField::some(AgentId { value: "remy".into() }),
    };
    let removed = host
        .post(&issuer, REMOVE_MEMBER, remove.clone(), StatusCode::OK)
        .await?;
    let removed = RemoveMemberResponse::decode_from_slice(&removed)?.team;
    assert_eq!(removed.revision, Some(4));
    assert!(!removed.member_ids.iter().any(|member| member.value == "remy"));

    host.process.kill().await?;
    host = RunningHost::start(host_command()?, &setup, &issuer).await?;
    assert_eq!(host.team(&issuer).await?.team, removed);

    assert!(
        remy.roster(&peer::RosterRequest {
            attachment_ref: remy_peer.attachment.attachment_ref.clone(),
            ..Default::default()
        })
        .await
        .is_err_and(denied),
        "removed member still read roster"
    );
    assert!(
        remy.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: remy_peer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied),
        "removed member still prepared the paused assignment"
    );
    assert!(
        remy.send(&assignment(&remy_peer, &sender, "after-remove"))
            .await
            .is_err_and(denied),
        "removed member could still send"
    );
    assert!(
        quinn
            .send(&assignment(&sender, &remy_peer, "to-removed"))
            .await
            .is_err_and(denied),
        "revoked destination remained reachable"
    );

    let add = AddMemberRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        expected_revision: Some(4),
        agent_id: MessageField::some(AgentId { value: "remy".into() }),
    };
    let rejoined = host.post(&issuer, ADD_MEMBER, add, StatusCode::OK).await?;
    let rejoined = AddMemberResponse::decode_from_slice(&rejoined)?.team;
    assert_eq!(rejoined.revision, Some(5));
    assert!(rejoined.member_ids.iter().any(|member| member.value == "remy"));
    assert_eq!(host.team(&issuer).await?.team, rejoined);

    // Stale fence from before the remove must not strip a rejoined member.
    host.post(&issuer, REMOVE_MEMBER, remove, StatusCode::CONFLICT).await?;
    assert_eq!(host.team(&issuer).await?.team, rejoined);

    // Rejoining cannot release the operator hold.
    let activity = host.activity(&issuer).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].status.as_deref(), Some("paused"));
    assert!(!String::from_utf8_lossy(&activity.encode_to_vec()).contains(PRIVATE));
    let after = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: remy_peer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await;
    match after {
        Ok(batch) => {
            ensure!(
                !batch.batch.is_set(),
                "rejoined member regained the pre-removal paused assignment"
            );
            ensure!(
                batch
                    .messages
                    .iter()
                    .all(|message| message.text.as_deref() != Some(PRIVATE)),
                "rejoined member saw pre-removal private text"
            );
        }
        Err(error) => ensure!(denied(error), "unexpected prepare failure after rejoin"),
    }

    host.control(&issuer, &id, "cancel", 2).await?;
    host.process.kill().await?;
    Ok(())
}
