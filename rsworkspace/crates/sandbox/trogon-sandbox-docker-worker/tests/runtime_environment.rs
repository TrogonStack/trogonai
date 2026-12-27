//! A command started after a runtime Agent Vault binding sees the binding's sentinel, on every Docker worker path
//! that starts a command in a lease: a synchronous command, a detached command and a terminal.
//!
//! A subscriber on the lease's runtime environment subject stands in for the egress proxy daemon. The worker asks it
//! over the same NATS connection it asks a real proxy on.
//!
//! ```text
//! cargo test -p trogon-sandbox-docker-worker --test runtime_environment
//! ```

mod docker_support;

use docker_support::{TestResult, build_provider, fresh_lease_id, lease_request, wait_completed};

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use futures::StreamExt as _;
use trogon_sandbox_contract::{
    BootMode, CommandDeadline, CommandEnv, EnvVarName, LeaseId, OutputRetention, StdinMode, StreamedOutput,
    TerminalDimension, TerminalId, TerminalOp, TerminalOutput, TerminalRequest, TerminalResponse,
};
use trogon_sandbox_docker_worker::terminal::DockerTerminals;
use trogon_sandbox_protocol::{Provider, RealValue, RuntimeEnvironment, Sentinel, TerminalReplayRing, subjects};

const VARIABLE: &str = "VAULT_BOUND_KEY";

/// Answers the lease's runtime environment requests with one sentinel for `VARIABLE`, like a proxy daemon after a bind.
async fn answer_as_the_proxy(
    client: &async_nats::Client,
    lease: &LeaseId,
) -> TestResult<(Sentinel, tokio::task::JoinHandle<()>)> {
    let sentinel = Sentinel::mint(&RealValue::new("sk-live-docker-runtime-binding-0123456789".to_owned()));
    let payload = RuntimeEnvironment::new([(EnvVarName::new(VARIABLE)?, &sentinel)]).encode();
    let mut requests = client.subscribe(subjects::egress_runtime_environment(lease)).await?;
    trogon_nats::test_support::confirm_subscribed(client).await?;
    let responder = client.clone();
    let task = tokio::spawn(async move {
        while let Some(message) = requests.next().await {
            if let Some(reply) = message.reply {
                let _ = responder.publish(reply, payload.clone().into()).await;
            }
        }
    });
    Ok((sentinel, task))
}

fn print_variable() -> Vec<String> {
    vec!["sh".to_string(), "-c".to_string(), format!("echo value=${VARIABLE}")]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_synchronous_command_sees_the_runtime_sentinel_and_keeps_its_own_value_over_it() -> TestResult {
    let provider = build_provider("runtime_env_sync").await?;
    let nats = async_nats::connect(provider.server.address()).await?;
    let lease_id = fresh_lease_id();
    provider
        .lease(&lease_request("runtime-env-sync", BootMode::Bare)?, &lease_id)
        .await?;
    let (sentinel, responder) = answer_as_the_proxy(&nats, &lease_id).await?;

    let output = provider
        .run_command_for_lease(
            &lease_id,
            print_variable(),
            None,
            &CommandEnv::default(),
            30,
            None,
            StreamedOutput::Disabled,
            usize::MAX,
        )
        .await?;
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        format!("value={}", sentinel.as_str())
    );

    let own = CommandEnv::new(BTreeMap::from([(VARIABLE.to_string(), "explicit".to_string())]))?;
    let output = provider
        .run_command_for_lease(
            &lease_id,
            print_variable(),
            None,
            &own,
            30,
            None,
            StreamedOutput::Disabled,
            usize::MAX,
        )
        .await?;
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "value=explicit");

    responder.abort();
    provider.cancel(&lease_id).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_started_before_any_binding_sees_nothing_and_one_started_after_sees_the_sentinel() -> TestResult {
    let provider = build_provider("runtime_env_detached").await?;
    let nats = async_nats::connect(provider.server.address()).await?;
    let lease_id = fresh_lease_id();
    provider
        .lease(&lease_request("runtime-env-detached", BootMode::Bare)?, &lease_id)
        .await?;

    let start = |provider: Arc<docker_support::Rig>, lease_id: LeaseId| async move {
        provider
            .run_command_for_lease_detached(
                &lease_id,
                print_variable(),
                None,
                &CommandEnv::default(),
                30,
                None,
                StreamedOutput::Disabled,
                StdinMode::Closed,
                OutputRetention::Buffer,
                CommandDeadline::Timeout,
                usize::MAX,
                None,
            )
            .await
    };
    let provider = Arc::new(provider);

    let before = start(Arc::clone(&provider), lease_id.clone()).await?;
    let before = wait_completed(&provider, &lease_id, &before, Duration::from_secs(20)).await?;
    assert_eq!(String::from_utf8_lossy(&before.stdout).trim(), "value=");

    let (sentinel, responder) = answer_as_the_proxy(&nats, &lease_id).await?;
    let after = start(Arc::clone(&provider), lease_id.clone()).await?;
    let after = wait_completed(&provider, &lease_id, &after, Duration::from_secs(20)).await?;
    assert_eq!(
        String::from_utf8_lossy(&after.stdout).trim(),
        format!("value={}", sentinel.as_str())
    );

    responder.abort();
    provider.cancel(&lease_id).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_opened_after_a_binding_sees_the_sentinel() -> TestResult {
    let provider = build_provider("runtime_env_terminal").await?;
    let nats = async_nats::connect(provider.server.address()).await?;
    let lease_id = fresh_lease_id();
    provider
        .lease(&lease_request("runtime-env-terminal", BootMode::Bare)?, &lease_id)
        .await?;
    let (sentinel, responder) = answer_as_the_proxy(&nats, &lease_id).await?;

    let terminals = Arc::new(DockerTerminals::with_replay_bytes(TerminalReplayRing::DEFAULT_CAPACITY));
    let terminal_id = TerminalId::new(format!("t{}", docker_support::fresh_id()))?;
    let mut frames = nats.subscribe(subjects::terminal_output(&terminal_id)).await?;
    trogon_nats::test_support::confirm_subscribed(&nats).await?;
    let request = |op: TerminalOp| -> TestResult<Vec<u8>> {
        Ok(serde_json::to_vec(&TerminalRequest {
            lease_id: lease_id.clone(),
            terminal_id: terminal_id.clone(),
            op,
        })?)
    };
    let opened = terminals
        .handle(
            &provider,
            &nats,
            &request(TerminalOp::Open {
                cols: TerminalDimension::new(100)?,
                rows: TerminalDimension::new(30)?,
                cmd: Vec::new(),
                env: BTreeMap::new(),
                cwd: None,
                resume_from: None,
            })?,
        )
        .await;
    assert!(matches!(opened, TerminalResponse::Opened { .. }), "{opened:?}");
    let typed = base64::engine::general_purpose::STANDARD.encode(format!("echo seen-${VARIABLE}-end\n"));
    terminals
        .handle(
            &provider,
            &nats,
            &request(TerminalOp::Input {
                data: trogon_sandbox_contract::TerminalInput::new(typed)?,
            })?,
        )
        .await;

    let wanted = format!("seen-{}-end", sentinel.as_str());
    let seen = tokio::time::timeout(Duration::from_secs(20), async {
        let mut text = String::new();
        while let Some(message) = frames.next().await {
            if let Ok(TerminalOutput::Data { data, .. }) = serde_json::from_slice(&message.payload)
                && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data.as_str())
            {
                text.push_str(&String::from_utf8_lossy(&bytes));
                if text.contains(&wanted) {
                    return Ok(text);
                }
            }
        }
        Err(format!("output ended before {wanted:?}; saw {text:?}"))
    })
    .await??;
    assert!(seen.contains(&wanted));

    terminals.handle(&provider, &nats, &request(TerminalOp::Close)?).await;
    responder.abort();
    provider.cancel(&lease_id).await?;
    Ok(())
}
