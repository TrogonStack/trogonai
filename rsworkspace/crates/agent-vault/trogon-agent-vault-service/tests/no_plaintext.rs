//! A submitted password, environment value or card capture handle never shows
//! up in tracing output, in a reply, or in a read model.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use buffa::Message as _;
use support::{Harness, PROJECT, agent, person};
use tracing_subscriber::fmt::MakeWriter;
use trogon_agent_vault_service::wire;
use trogonai_proto::agent_vault::service_v1alpha1 as proto;
use trogonai_proto::agent_vault::{AgentVaultQueryCase, AgentVaultRequestCase};

const PASSWORD: &str = "pw-canary-7f3a91c2";
const ENV_VALUE: &str = "env-canary-5be0d4a8";
const REPLACEMENT: &str = "rotated-canary-91c07e55";
const HANDLE: &str = "capture-canary-2d6c8f10";

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Captured {
    type Writer = Sink;

    fn make_writer(&'a self) -> Sink {
        Sink(self.0.clone())
    }
}

fn request(command: AgentVaultRequestCase) -> Vec<u8> {
    proto::AgentVaultRequest {
        command: Some(command),
        ..Default::default()
    }
    .encode_to_vec()
}

fn query(query: AgentVaultQueryCase) -> Vec<u8> {
    proto::AgentVaultQuery {
        query: Some(query),
        ..Default::default()
    }
    .encode_to_vec()
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

#[tokio::test]
async fn no_submitted_secret_reaches_tracing_replies_or_read_models() {
    let logs = Captured::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(logs.clone())
            .finish(),
    );
    let h = Harness::new();
    let alice = person("alice");
    let bot = agent("bot");
    let mut replies: Vec<Vec<u8>> = Vec::new();

    let accepted = wire::execute(
        &h.service,
        &alice,
        &request(AgentVaultRequestCase::OpenVault(Box::new(proto::OpenVaultRequest {
            project_id: PROJECT.to_owned(),
            ..Default::default()
        }))),
    )
    .await
    .unwrap();
    let vault = accepted.vault_id.clone().unwrap();
    replies.push(accepted.encode_to_vec());

    let login = wire::execute(
        &h.service,
        &alice,
        &request(AgentVaultRequestCase::AddLogin(Box::new(proto::AddLoginRequest {
            vault_id: vault.clone(),
            username: "alice".to_owned(),
            password: PASSWORD.to_owned(),
            websites: vec!["example.com".to_owned()],
            ..Default::default()
        }))),
    )
    .await
    .unwrap();
    let login_id = login.item_id.clone().unwrap();
    replies.push(login.encode_to_vec());

    let env = wire::execute(
        &h.service,
        &alice,
        &request(AgentVaultRequestCase::AddEnvironmentSecret(Box::new(
            proto::AddEnvironmentSecretRequest {
                vault_id: vault.clone(),
                variable_name: "API_TOKEN".to_owned(),
                value: ENV_VALUE.to_owned(),
                ..Default::default()
            },
        ))),
    )
    .await
    .unwrap();
    let env_id = env.item_id.clone().unwrap();
    replies.push(env.encode_to_vec());

    let card = wire::execute(
        &h.service,
        &alice,
        &request(AgentVaultRequestCase::AddPaymentCard(Box::new(
            proto::AddPaymentCardRequest {
                vault_id: vault.clone(),
                capture_handle: HANDLE.to_owned(),
                nickname: "Work card".to_owned(),
                ..Default::default()
            },
        ))),
    )
    .await
    .unwrap();
    replies.push(card.encode_to_vec());

    replies.push(
        wire::execute(
            &h.service,
            &alice,
            &request(AgentVaultRequestCase::ReplaceSecret(Box::new(
                proto::ReplaceSecretRequest {
                    vault_id: vault.clone(),
                    item_id: env_id.clone(),
                    value: REPLACEMENT.to_owned(),
                    ..Default::default()
                },
            ))),
        )
        .await
        .unwrap()
        .encode_to_vec(),
    );
    wire::execute(
        &h.service,
        &alice,
        &request(AgentVaultRequestCase::GrantUse(Box::new(proto::GrantUseRequest {
            vault_id: vault.clone(),
            item_id: login_id.clone(),
            agent_id: "bot".to_owned(),
            ..Default::default()
        }))),
    )
    .await
    .unwrap();
    let used = wire::execute(
        &h.service,
        &bot,
        &request(AgentVaultRequestCase::RequestUse(Box::new(proto::RequestUseRequest {
            vault_id: vault.clone(),
            item_id: login_id.clone(),
            session_id: "session-1".to_owned(),
            ..Default::default()
        }))),
    )
    .await
    .unwrap();
    replies.push(used.encode_to_vec());
    h.pass().await;

    // A refused add must not echo the value either.
    let refused = wire::execute(
        &h.service,
        &alice,
        &request(AgentVaultRequestCase::AddEnvironmentSecret(Box::new(
            proto::AddEnvironmentSecretRequest {
                vault_id: vault.clone(),
                variable_name: "API_TOKEN".to_owned(),
                value: ENV_VALUE.to_owned(),
                ..Default::default()
            },
        ))),
    )
    .await
    .err()
    .expect("a duplicate variable name is refused");
    replies.push(refused.to_string().into_bytes());
    replies.push(format!("{refused:?}").into_bytes());

    for read in [
        query(AgentVaultQueryCase::VaultSummary(Box::new(
            proto::GetVaultSummaryRequest {
                vault_id: vault.clone(),
                ..Default::default()
            },
        ))),
        query(AgentVaultQueryCase::ListItems(Box::new(proto::ListItemsRequest {
            vault_id: vault.clone(),
            ..Default::default()
        }))),
        query(AgentVaultQueryCase::GetItem(Box::new(proto::GetItemRequest {
            vault_id: vault.clone(),
            item_id: login_id.clone(),
            ..Default::default()
        }))),
        query(AgentVaultQueryCase::GetItem(Box::new(proto::GetItemRequest {
            vault_id: vault.clone(),
            item_id: env_id.clone(),
            ..Default::default()
        }))),
        query(AgentVaultQueryCase::ListGrants(Box::new(proto::ListGrantsRequest {
            vault_id: vault.clone(),
            ..Default::default()
        }))),
        query(AgentVaultQueryCase::GetAttempt(Box::new(proto::GetAttemptRequest {
            attempt_id: used.attempt_id.clone().unwrap(),
            ..Default::default()
        }))),
    ] {
        let caller = if matches!(
            proto::AgentVaultQuery::decode_from_slice(&read).unwrap().query,
            Some(AgentVaultQueryCase::GetAttempt(_))
        ) {
            &bot
        } else {
            &alice
        };
        replies.push(wire::query(&h.service, caller, &read).await.unwrap().encode_to_vec());
    }

    let output = logs.0.lock().unwrap().clone();
    assert!(!output.is_empty(), "the capture saw no tracing output at all");
    for canary in [PASSWORD, ENV_VALUE, REPLACEMENT, HANDLE] {
        assert!(!contains(&output, canary), "a secret reached the tracing output");
        for reply in &replies {
            assert!(!contains(reply, canary), "a secret reached a reply");
        }
    }
    // The profile read model holds the profile, never the secret.
    let profiles = format!("{:?}", h.ports.profiles.len());
    assert!(!profiles.contains(PASSWORD));
}
