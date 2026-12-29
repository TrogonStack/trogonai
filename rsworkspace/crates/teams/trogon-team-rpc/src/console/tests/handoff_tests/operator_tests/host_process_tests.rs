mod membership_tests;

use super::super::{agent, issuer::Issuer};
use super::*;
use anyhow::{anyhow, ensure};
use std::net::SocketAddr;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Child,
};

const STAGES: [&str; 5] = ["accepted", "intake", "prepared", "application_acknowledged", "settled"];

#[derive(Default)]
struct HandoffTrace([usize; 5]);

impl HandoffTrace {
    async fn drain(&mut self, host: &mut RunningHost, until_complete: bool) -> Result<()> {
        timeout(Duration::from_secs(20), async {
            while let Some(line) = host.trace_lines.next_line().await? {
                // Exact allowlist also rejects private fields, IDs and false Work completion.
                let index = STAGES
                    .iter()
                    .position(|stage| line.trim() == format!("peer event append confirmed trogonai.peer.stage={stage}"))
                    .ok_or_else(|| anyhow!("unexpected host trace format"))?;
                self.0[index] += 1;
                ensure!(self.0[index] <= 2, "duplicate host stage");
                if until_complete && self.0 == [2; 5] {
                    break;
                }
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }
}

struct RunningHost {
    process: Child,
    trace_lines: tokio::io::Lines<BufReader<tokio::process::ChildStderr>>,
    endpoint: SocketAddr,
    http: reqwest::Client,
}

impl RunningHost {
    async fn start(mut command: Command, setup: &Setup, issuer: &Issuer) -> Result<Self> {
        setup.configure_host(&mut command);
        let mut process = command
            .args([
                "--listen",
                "127.0.0.1:0",
                "--origin",
                ORIGIN,
                "--audience",
                "console",
                "--issuer",
                &issuer.endpoint,
            ])
            .env("TROGONAI_TEAM_OIDC_CA_PEM", &issuer.ca)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stderr = process.stderr.take().ok_or_else(|| anyhow!("missing host stderr"))?;
        let output = process.stdout.take().ok_or_else(|| anyhow!("missing host stdout"))?;
        let mut stdout = BufReader::new(output).lines();
        let address = timeout(Duration::from_secs(25), stdout.next_line())
            .await??
            .ok_or_else(|| anyhow!("Team host exited before reporting its address"))?;
        let endpoint: SocketAddr = address.parse()?;
        ensure!(
            endpoint.ip().is_loopback() && endpoint.port() != 0,
            "unexpected host address"
        );
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            process,
            trace_lines: BufReader::new(stderr).lines(),
            endpoint,
            http,
        })
    }

    async fn post(&self, issuer: &Issuer, path: &str, body: impl Message, expected: StatusCode) -> Result<Vec<u8>> {
        let response = self
            .http
            .post(format!("http://{}{path}", self.endpoint))
            .headers(issuer.headers.clone())
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/proto")
            .header("connect-protocol-version", "1")
            .body(body.encode_to_vec())
            .send()
            .await?;
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
        Ok(response.bytes().await?.to_vec())
    }

    async fn activity(&self, issuer: &Issuer) -> Result<GetActivityResponse> {
        let response = self.post(issuer, ACTIVITY, query(), StatusCode::OK).await?;
        Ok(GetActivityResponse::decode_from_slice(&response)?)
    }

    async fn control(&self, issuer: &Issuer, id: &str, action: &str, revision: u64) -> Result<()> {
        let change = ControlHandoffRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            handoff_id: Some(id.into()),
            action: Some(action.into()),
            expected_revision: Some(revision),
            request_id: Some(format!("host-{action}")),
            reason: Some("Check assignment before delivery".into()),
        };
        let body = self.post(issuer, CONTROL, change, StatusCode::OK).await?;
        let result = ControlHandoffResponse::decode_from_slice(&body)?;
        assert_eq!(result.entry.revision, Some(revision + 1));
        Ok(())
    }
}

#[tokio::test]
async fn packaged_host_rediscovers_issuer_and_resumes_offline_handoff_after_process_loss() -> Result<()> {
    let broker = Broker::start().await?;
    let Some(mut command) = broker.host_process()? else {
        return Ok(());
    };
    command.arg("--trace-handoffs");
    let issuer = Issuer::start(&setup::project().value).await?;
    let setup = Setup::new(jetstream::new(broker.service().await?)).await?;
    setup
        .roles
        .put(&issuer.membership_key(), ProjectRole::Administrator.as_str().into())
        .await?;
    let mut host = RunningHost::start(command, &setup, &issuer).await?;
    assert!(host.activity(&issuer).await?.entries.is_empty());
    let worker = |name| {
        broker
            .peer_process(name)?
            .ok_or_else(|| anyhow!("missing packaged peer"))
    };
    let mut enroll = worker("remy")?;
    enroll.arg("enroll");
    let reviewer = packaged_tests::invoke(enroll, None).await?;
    let task = agent::assignment_text().await?;
    let send = async || -> Result<String> {
        let mut sender = worker("quinn")?;
        sender.args(["send", "--to", &reviewer, "--request-id", "process-recovery"]);
        packaged_tests::invoke(sender, Some(&task)).await
    };
    let id = send().await?;
    host.control(&issuer, &id, "pause", 1).await?;
    host.process.kill().await?;
    let mut traces = HandoffTrace::default();
    traces.drain(&mut host, false).await?;
    assert_eq!(traces.0[0], 1);
    drop(host);
    let mut replacement_command = broker.host_process()?.ok_or_else(|| anyhow!("missing host"))?;
    replacement_command.arg("--trace-handoffs");
    let mut replacement = RunningHost::start(replacement_command, &setup, &issuer).await?;
    let pending = replacement.activity(&issuer).await?;
    assert_eq!(pending.entries.len(), 1);
    assert_eq!(pending.entries[0].handoff_id.as_deref(), Some(id.as_str()));
    assert_eq!(pending.entries[0].status.as_deref(), Some("paused"));
    assert_eq!(send().await?, id);
    replacement.control(&issuer, &id, "resume", 2).await?;
    let mut expected = task;
    for (name, prefix, session) in [
        ("remy", "checkout_reviewer", "session-remy"),
        ("quinn", "checkout_lead", "session-quinn"),
    ] {
        let completed = agent::responder(broker.service().await?, prefix, session, expected).await?;
        let mut consumer = worker(name)?;
        consumer.args(["run", "--acp-prefix", prefix, "--max-turns", "1"]);
        ensure!(
            packaged_tests::invoke(consumer, None).await?.is_empty(),
            "unexpected worker output"
        );
        expected = completed.await??;
    }
    let result = replacement.activity(&issuer).await?;
    assert_eq!(result.entries.len(), 2);
    assert!(
        result
            .entries
            .iter()
            .all(|e| e.status.as_deref() == Some("acknowledged"))
    );
    assert_eq!(
        result
            .entries
            .iter()
            .filter(|e| e.reply_to.as_deref() == Some(&id))
            .count(),
        1
    );
    traces.drain(&mut replacement, true).await?;
    assert_eq!(traces.0, [2; 5]);

    setup
        .roles
        .put(&issuer.membership_key(), ProjectRole::Member.as_str().into())
        .await?;
    replacement
        .post(&issuer, ACTIVITY, query(), StatusCode::FORBIDDEN)
        .await?;
    setup.remove_remy().await?;
    let mut rejected = worker("quinn")?;
    rejected.args(["send", "--to", &reviewer, "--request-id", "removed"]);
    ensure!(
        !run_command(rejected, Some("another assignment"))
            .await?
            .status
            .success(),
        "revoked destination remained reachable"
    );
    replacement.process.kill().await?;
    traces.drain(&mut replacement, false).await?;
    Ok(())
}
