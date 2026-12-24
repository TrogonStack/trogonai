//! Bind a broker-authorized command subject to one identity at startup.
use std::time::Duration;

use crate::{
    Principal, Repository, Service, valid_token,
    wire::{Command, CommandReply, Receipt, command_reply},
};
use anyhow::{Context as _, Result, ensure};
use async_nats::Client;
use futures_util::StreamExt;
use prost::Message;

pub(crate) fn subject(project: &str, grant: &str) -> Result<String> {
    ensure!(valid_token(project) && valid_token(grant), "invalid project or grant");
    Ok(format!("trogonai.verification.v1.command.{project}.{grant}"))
}

pub async fn request(client: &Client, grant: &str, cmd: &Command) -> Result<Receipt> {
    let subject = subject(&cmd.project, grant)?;
    exchange(client, subject, cmd.encode_to_vec(), &cmd.id).await
}

pub(crate) async fn exchange(client: &Client, subject: String, payload: Vec<u8>, id: &str) -> Result<Receipt> {
    let reply = tokio::time::timeout(Duration::from_secs(30), client.request(subject, payload.into()))
        .await
        .context("command outcome unknown, recover by original ID")?
        .context("no command reply, recover by original ID")?;
    match CommandReply::decode(reply.payload)?.result.context("empty reply")? {
        command_reply::Result::Receipt(receipt) if receipt.id == id => Ok(receipt),
        command_reply::Result::Receipt(_) => anyhow::bail!("mismatched command reply"),
        command_reply::Result::Error(message) => anyhow::bail!("{message}"),
    }
}

pub async fn serve<J: Repository>(
    client: &Client,
    service: &Service<J>,
    principal: Principal<'_>,
    grant: &str,
) -> Result<()> {
    ensure!(
        valid_token(principal.actor) && valid_token(principal.role) && principal.role != "publisher",
        "invalid grant binding"
    );
    let address = subject(principal.project, grant)?;
    let mut inbox = client
        .queue_subscribe(address.clone(), "verification-writers".into())
        .await?;
    client.flush().await?;
    while let Some(message) = inbox.next().await {
        let Some(reply) = message.reply else { continue };
        if message.subject.as_str() != address || !reply.as_str().starts_with("_INBOX.") {
            continue;
        }
        let result = match Command::decode(message.payload.clone()) {
            Ok(command) if command.encode_to_vec() == message.payload && command.project == principal.project => {
                match service.submit(principal, &command).await {
                    Ok(receipt) => command_reply::Result::Receipt(receipt),
                    Err(_) => command_reply::Result::Error(
                        "no receipt available, verify access and retry with the original command ID".into(),
                    ),
                }
            }
            _ => command_reply::Result::Error("invalid verification command".into()),
        };
        client
            .publish(reply, CommandReply { result: Some(result) }.encode_to_vec().into())
            .await?;
    }
    anyhow::bail!("command subscription ended")
}
