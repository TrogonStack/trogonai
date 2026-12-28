use anyhow::{Result, anyhow, ensure};
use clap::{Parser, Subcommand};
use std::io::Read;
use trogon_peer::{IdempotencyKey, PeerId};
use trogon_peer_context::MAX_MESSAGE_BYTES;
use trogon_peer_nats::{
    PeerAccount, PeerCaller, PeerConnectionId, PeerRequestTimeout, PeerRequester, PeerRequesterConfig, PeerRpcClient,
    PeerTenant,
};
use trogon_team_rpc::{AcpTurn, authenticated_worker, run_attached};
use trogonai_proto::peers::v1alpha1::{AttachmentRef, DetachRequest, EnrollRequest, SendRequest};
use uuid::Uuid;

/// Connect a managed Agent to its existing ACP Session and process private assignments.
#[derive(Parser)]
struct Options {
    #[arg(long)]
    tenant: String,
    /// Subject principal bound to this worker by the broker.
    #[arg(long)]
    caller: String,
    /// Broker-granted reply inbox partition.
    #[arg(long)]
    connection: String,
    #[arg(long)]
    installation: String,
    /// Native Session ID from the authoritative Session binding.
    #[arg(long)]
    session: String,
    #[arg(long)]
    collaboration: String,
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Print this Session's stable Peer ID and detach.
    Enroll,
    /// Assign a private task from standard input. Prints the accepted message ID.
    Send {
        #[arg(long)]
        to: String,
        /// Reuse the original key and identical input bytes on retry.
        #[arg(long)]
        request_id: String,
    },
    /// Deliver assignments and correlated replies to this dedicated ACP Session.
    Run {
        #[arg(long)]
        acp_prefix: String,
        /// Maximum number of autonomous ACP turns in this worker invocation.
        #[arg(long, default_value = "32")]
        max_turns: std::num::NonZeroU32,
    },
}

fn read_assignment(operation: &Operation, input: impl Read) -> Result<Option<SendRequest>> {
    let Operation::Send { to, request_id } = operation else {
        return Ok(None);
    };
    let recipient = PeerId::parse(to)?;
    let key = IdempotencyKey::new(request_id)?;
    ensure!(!key.as_str().starts_with("managed-reply-"), "reserved request ID");
    let mut text = String::new();
    input
        .take(MAX_MESSAGE_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|_| anyhow!("cannot read UTF-8 assignment"))?;
    ensure!(
        !text.trim().is_empty() && text.len() <= MAX_MESSAGE_BYTES,
        "invalid private assignment size"
    );
    Ok(Some(SendRequest {
        recipient_peer_id: Some(recipient.to_string()),
        idempotency_key: Some(key.as_str().to_owned()),
        text: Some(text),
        ..Default::default()
    }))
}

async fn execute(
    rpc: &PeerRpcClient,
    client: async_nats::Client,
    reference: &AttachmentRef,
    session: &str,
    operation: Operation,
    assignment: Option<SendRequest>,
) -> Result<()> {
    match operation {
        Operation::Enroll => {
            let peer = PeerId::parse(reference.peer_id.as_deref().ok_or_else(|| anyhow!("missing peer ID"))?)?;
            println!("{peer}");
        }
        Operation::Send { .. } => {
            let mut request = assignment.ok_or_else(|| anyhow!("missing assignment"))?;
            request.attachment_ref = reference.clone().into();
            let accepted = rpc
                .send(&request)
                .await
                .map_err(|_| anyhow!("assignment unconfirmed, retry with the same request ID"))?;
            let id = accepted
                .message
                .message_id
                .as_deref()
                .ok_or_else(|| anyhow!("missing assignment ID"))?;
            println!("{}", trogon_peer::MessageId::new(id)?.as_str());
        }
        Operation::Run { acp_prefix, max_turns } => {
            let mut turn = AcpTurn::connect(client, &acp_prefix, session).await?;
            run_attached(rpc, reference, max_turns, async |id, prompt| {
                turn.prompt(id, prompt).await
            })
            .await?;
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    let assignment = read_assignment(&options.operation, std::io::stdin().lock())?;
    let account = PeerAccount::TenantAccount {
        tenant: PeerTenant::new(options.tenant)?,
    };
    let config = PeerRequesterConfig::new(
        account,
        PeerCaller::new(&options.caller)?,
        PeerConnectionId::new(options.connection)?,
        PeerRequestTimeout::new(PeerRequestTimeout::MAX)?,
    );
    let client = authenticated_worker(&config).await?;
    let rpc = PeerRpcClient::new(
        PeerRequester::new(client.clone(), config),
        grpc_nats_micro::ContentType::Protobuf,
    );
    let enrollment = rpc
        .enroll(&EnrollRequest {
            installation_id: Some(options.installation),
            native_session_id: Some(options.session.clone()),
            collaboration_ref: Some(options.collaboration),
            connector_id: Some(Uuid::new_v4().simple().to_string()),
            display_name: Some(options.caller),
        })
        .await
        .map_err(|_| anyhow!("managed enrollment denied or unavailable"))?;
    let reference = enrollment
        .attachment
        .attachment_ref
        .as_option()
        .ok_or_else(|| anyhow!("missing attachment"))?;
    let outcome = tokio::select! {
        outcome = execute(&rpc, client.clone(), reference, &options.session, options.operation, assignment) => outcome,
        signal = tokio::signal::ctrl_c() => signal.map_err(Into::into),
    };
    let detach = rpc
        .detach(&DetachRequest {
            attachment_ref: reference.clone().into(),
        })
        .await;
    client.drain().await?;
    outcome?;
    detach.map_err(|_| anyhow!("cannot detach managed peer"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_input_is_bounded_and_retries_preserve_bytes() -> Result<()> {
        let command = Operation::Send {
            to: "a".repeat(64),
            request_id: "checkout-1".into(),
        };
        for bytes in [vec![], vec![0xff], vec![b'x'; MAX_MESSAGE_BYTES + 1]] {
            assert!(read_assignment(&command, bytes.as_slice()).is_err());
        }
        let request = read_assignment(&command, "review\n".as_bytes())?.ok_or_else(|| anyhow!("assignment"))?;
        assert_eq!(request.text.as_deref(), Some("review\n"));
        assert_eq!(request.idempotency_key.as_deref(), Some("checkout-1"));
        assert!(!request.attachment_ref.is_set());
        Ok(())
    }
}
