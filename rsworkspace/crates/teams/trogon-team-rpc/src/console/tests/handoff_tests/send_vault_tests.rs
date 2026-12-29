use super::{Broker, Setup, assignment, enrollment, receive};
use anyhow::Result;
use async_nats::jetstream;
use buffa::Enumeration as _;
use trogon_peer_nats::PeerRpcClientError;
use trogonai_proto::google::rpc::Code;
use trogonai_proto::peers::v1alpha1 as peer;

const ORIGINAL: &str = "Review the payment retry after a timeout";
const SAME_SIZE: &str = "Accept the payment retry after a timeout";
const DIFFERENT_SIZE: &str = "Different body";

fn conflict(error: PeerRpcClientError) -> bool {
    matches!(
        error,
        PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
            if fault.status().code == Code::FAILED_PRECONDITION.to_i32()
    )
}

async fn peer_vault_writes(js: &jetstream::Context) -> Result<u64> {
    let vault = js.get_key_value("PEER_VAULT_demo").await?;
    Ok(vault.stream.get_info().await?.state.last_sequence)
}

#[tokio::test]
async fn repeated_direct_peer_sends_keep_one_vault_write_over_tls() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;

    let key = "vault-keep-one";
    let mut work = assignment(&lead, &reviewer, key);
    work.text = Some(ORIGINAL.into());
    assert_eq!(ORIGINAL.len(), SAME_SIZE.len());
    assert_ne!(ORIGINAL.len(), DIFFERENT_SIZE.len());

    let accepted = quinn.send(&work).await?;
    assert!(accepted.message.is_set());
    let writes = peer_vault_writes(&setup.js).await?;
    assert!(writes > 0, "first send must seal into PEER_VAULT_demo");

    assert_eq!(quinn.send(&work).await?, accepted);
    assert_eq!(peer_vault_writes(&setup.js).await?, writes);

    let receipt = quinn
        .status(&peer::StatusRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            idempotency_key: Some(key.into()),
        })
        .await?;
    assert_eq!(receipt.message, accepted.message);

    let mut same_size = work.clone();
    same_size.text = Some(SAME_SIZE.into());
    assert!(quinn.send(&same_size).await.is_err_and(conflict));
    assert_eq!(peer_vault_writes(&setup.js).await?, writes);

    let mut different_size = work.clone();
    different_size.text = Some(DIFFERENT_SIZE.into());
    assert!(quinn.send(&different_size).await.is_err_and(conflict));
    assert_eq!(peer_vault_writes(&setup.js).await?, writes);

    host.reconcile(0).await?;
    let delivered = receive(&remy, &reviewer).await?;
    assert_eq!(delivered.messages.len(), 1);
    assert_eq!(delivered.messages[0].metadata, accepted.message);
    assert_eq!(delivered.messages[0].text.as_deref(), Some(ORIGINAL));

    let parent = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing ID"))?;
    let mut reply = assignment(&reviewer, &lead, &format!("managed-reply-{parent}"));
    reply.reply_to_message_id = Some(parent.to_owned());
    reply.text = Some("Use an idempotency key".into());
    let response = remy.send(&reply).await?;
    let reply_writes = peer_vault_writes(&setup.js).await?;
    assert_eq!(remy.send(&reply).await?, response);
    assert_eq!(peer_vault_writes(&setup.js).await?, reply_writes);

    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
