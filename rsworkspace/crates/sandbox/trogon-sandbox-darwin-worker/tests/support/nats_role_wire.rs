use anyhow::{Context as _, Result, ensure};
use serde::Serialize;
use serde_json::json;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    net::TcpStream,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{ProviderKind, WorkerId};
use trogon_sandbox_protocol::subjects;

use super::Role;

#[path = "nats_role_wire_header.rs"]
mod header;
#[path = "nats_role_reply_subject.rs"]
mod reply_subject;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Publish,
    Subscribe,
}

#[derive(PartialEq, Eq)]
enum Frame {
    Pong,
    Ping,
    Okay,
    Info,
    AuthorizationDenied,
    PermissionDenied {
        action: Action,
        subject: String,
    },
    Message {
        subject: String,
        reply: Option<reply_subject::ReplySubject>,
        payload: Vec<u8>,
    },
}

#[derive(Clone, Copy)]
enum Credentials {
    Anonymous,
    Valid(Role),
    InvalidPassword(Role),
}

#[derive(Debug, thiserror::Error)]
#[error("I/O failure ({kind:?}, OS code {os_code:?})")]
struct ProbeIoSourceError {
    kind: std::io::ErrorKind,
    os_code: Option<i32>,
}

impl From<std::io::Error> for ProbeIoSourceError {
    fn from(error: std::io::Error) -> Self {
        // Retain useful OS metadata without exposing arbitrary error payloads.
        Self {
            kind: error.kind(),
            os_code: error.raw_os_error(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum ProbeIoError {
    #[error("NATS probe connect failed")]
    Connect(#[source] ProbeIoSourceError),
    #[error("NATS probe connection ended")]
    Read(#[source] ProbeIoSourceError),
    #[error("NATS probe write failed")]
    Write(#[source] ProbeIoSourceError),
    #[error("incomplete NATS probe message")]
    Payload(#[source] ProbeIoSourceError),
}

struct Wire {
    stream: BufReader<TcpStream>,
}

impl Wire {
    async fn line(&mut self) -> Result<String> {
        let mut bytes = Vec::new();
        for _ in 0..8192 {
            bytes.push(
                self.stream
                    .read_u8()
                    .await
                    .map_err(|error| ProbeIoError::Read(error.into()))?,
            );
            if bytes.ends_with(b"\r\n") {
                bytes.truncate(bytes.len() - 2);
                return String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("invalid NATS probe frame"));
            }
        }
        anyhow::bail!("oversized NATS probe frame")
    }

    async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.stream
            .get_mut()
            .write_all(bytes)
            .await
            .map_err(|error| ProbeIoError::Write(error.into()).into())
    }

    async fn open(address: &str, credentials: Credentials) -> Result<Self> {
        let stream = TcpStream::connect(address)
            .await
            .map_err(|error| ProbeIoError::Connect(error.into()))?;
        let mut selected = Self {
            stream: BufReader::new(stream),
        };
        let greeting = selected.line().await?;
        let info: serde_json::Value =
            serde_json::from_str(greeting.strip_prefix("INFO ").context("NATS probe missing INFO")?)
                .map_err(|_| anyhow::anyhow!("invalid NATS probe INFO"))?;
        ensure!(
            info["auth_required"] == true && info["version"] == "2.14.2",
            "NATS probe requires pinned authenticated server"
        );
        let mut connect =
            json!({"verbose":false,"pedantic":true,"lang":"rust","version":"role-fixture-v1","protocol":1});
        match credentials {
            Credentials::Anonymous => {}
            Credentials::Valid(role) => {
                connect["user"] = json!(role.name());
                connect["pass"] = json!(role.password()?.as_str());
            }
            Credentials::InvalidPassword(role) => {
                connect["user"] = json!(role.name());
                connect["pass"] = json!("invalid-role-probe-password");
            }
        }
        let mut bytes = b"CONNECT ".to_vec();
        serde_json::to_writer(&mut bytes, &connect)?;
        bytes.extend_from_slice(b"\r\nPING\r\n");
        selected.send(&bytes).await?;
        Ok(selected)
    }

    async fn authenticated(address: &str, role: Role) -> Result<Self> {
        let mut selected = Self::open(address, Credentials::Valid(role)).await?;
        ensure!(
            selected.barrier().await?.is_empty(),
            "NATS probe authentication rejected"
        );
        Ok(selected)
    }

    async fn frame(&mut self) -> Result<Frame> {
        let line = self.line().await?;
        match line.as_str() {
            "PONG" => return Ok(Frame::Pong),
            "PING" => return Ok(Frame::Ping),
            "+OK" => return Ok(Frame::Okay),
            "-ERR 'Authorization Violation'" => return Ok(Frame::AuthorizationDenied),
            _ => {}
        }
        if let Some(info) = line.strip_prefix("INFO ") {
            serde_json::from_str::<serde_json::Value>(info).map_err(|_| anyhow::anyhow!("invalid NATS probe INFO"))?;
            return Ok(Frame::Info);
        }
        if let Some(frame) = permission(&line)? {
            return Ok(frame);
        }
        if let Some(header) = line.strip_prefix("MSG ") {
            let parsed = header::parse(header).context("invalid NATS probe message header")?;
            let size = parsed.payload_size;
            let mut payload = vec![0; size + 2];
            self.stream
                .read_exact(&mut payload)
                .await
                .map_err(|error| ProbeIoError::Payload(error.into()))?;
            ensure!(payload.ends_with(b"\r\n"), "invalid NATS probe message terminator");
            payload.truncate(size);
            return Ok(Frame::Message {
                subject: parsed.subject,
                reply: parsed.reply,
                payload,
            });
        }
        anyhow::bail!("unrecognized NATS probe frame")
    }

    async fn barrier(&mut self) -> Result<Vec<Frame>> {
        let mut observed = Vec::new();
        for _ in 0..32 {
            match self.frame().await? {
                Frame::Pong => return Ok(observed),
                Frame::Ping => self.send(b"PONG\r\n").await?,
                Frame::Okay | Frame::Info => {}
                frame => observed.push(frame),
            }
        }
        anyhow::bail!("NATS probe barrier exceeded frame bound")
    }

    async fn publish(&mut self, subject: &str, payload: &[u8]) -> Result<Vec<Frame>> {
        let mut bytes = format!("PUB {subject} {}\r\n", payload.len()).into_bytes();
        bytes.extend_from_slice(payload);
        bytes.extend_from_slice(b"\r\nPING\r\n");
        self.send(&bytes).await?;
        self.barrier().await
    }

    async fn subscribe(&mut self, subject: &str) -> Result<Vec<Frame>> {
        self.send(format!("SUB {subject} 1\r\nPING\r\n").as_bytes()).await?;
        self.barrier().await
    }
}

async fn authentication_denied(address: &str, credentials: Credentials) -> Result<()> {
    let mut wire = Wire::open(address, credentials).await?;
    for _ in 0..8 {
        match wire.frame().await? {
            Frame::AuthorizationDenied => return Ok(()),
            Frame::Info | Frame::Okay => {}
            Frame::Ping => wire.send(b"PONG\r\n").await?,
            _ => anyhow::bail!("NATS fixture did not reject unauthorized authentication"),
        }
    }
    anyhow::bail!("NATS authentication denial exceeded frame bound")
}

#[derive(Serialize)]
struct ProbeReceipt {
    role: &'static str,
    action: Action,
    subject: String,
    permission_error_verified: bool,
    witness_control_observed: bool,
    denied_delivery_observed: bool,
    protected_kv_unchanged_after_denial: Option<bool>,
}

async fn denied(
    address: &str,
    role: Role,
    action: Action,
    subject: &str,
    protected: Option<&async_nats::jetstream::kv::Store>,
) -> Result<ProbeReceipt> {
    if let Some(store) = protected {
        store
            .put("role-proof", "baseline".into())
            .await
            .map_err(|_| anyhow::anyhow!("NATS protected probe seed failed"))?;
    }
    let mut witness = Wire::authenticated(address, Role::Bootstrap).await?;
    ensure!(
        witness.subscribe(subject).await?.is_empty(),
        "privileged NATS probe witness could not subscribe"
    );
    let mut probe = Wire::authenticated(address, role).await?;
    let observed = match action {
        Action::Publish => probe.publish(subject, b"denied").await?,
        Action::Subscribe => probe.subscribe(subject).await?,
    };
    ensure!(
        observed
            == [Frame::PermissionDenied {
                action,
                subject: subject.to_owned()
            }],
        "NATS role probe lacks exact explicit permission denial"
    );
    if let Some(store) = protected {
        ensure!(
            store
                .get("role-proof")
                .await
                .map_err(|_| anyhow::anyhow!("NATS protected probe read failed"))?
                .as_deref()
                == Some(b"baseline".as_slice()),
            "denied NATS role operation changed protected state"
        );
    }
    let control = if let Some(store) = protected {
        store
            .put("role-proof", "control".into())
            .await
            .map_err(|_| anyhow::anyhow!("NATS protected probe positive control publish failed"))?;
        witness.send(b"PING\r\n").await?;
        witness.barrier().await?
    } else {
        witness.publish(subject, b"control").await?
    };
    ensure!(
        matches!(control.as_slice(), [Frame::Message { subject: received, payload, .. }]
            if received == subject && payload.as_slice() == b"control"),
        "NATS role probe witness missed control or observed denied delivery"
    );
    probe.send(b"PING\r\n").await?;
    ensure!(
        probe.barrier().await?.is_empty(),
        "denied NATS subscription received control"
    );
    if let Some(store) = protected {
        ensure!(
            store
                .get("role-proof")
                .await
                .map_err(|_| anyhow::anyhow!("NATS protected probe control read failed"))?
                .as_deref()
                == Some(b"control".as_slice()),
            "NATS protected probe positive control did not reach storage"
        );
    }
    Ok(ProbeReceipt {
        role: role.name(),
        action,
        subject: subject.to_owned(),
        permission_error_verified: true,
        witness_control_observed: true,
        denied_delivery_observed: false,
        protected_kv_unchanged_after_denial: protected.map(|_| true),
    })
}

pub(super) async fn qualify(server: &JetStreamTestServer) -> Result<serde_json::Value> {
    let address = server.address();
    authentication_denied(address, Credentials::Anonymous).await?;
    authentication_denied(address, Credentials::InvalidPassword(Role::Untrusted)).await?;
    let client = server.client().await;
    let store = async_nats::jetstream::new(client)
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "sandbox-api-keys".to_owned(),
            ..Default::default()
        })
        .await
        .map_err(|_| anyhow::anyhow!("NATS protected probe bucket setup failed"))?;
    let subjects = protected_subjects();
    let mut receipts = Vec::new();
    for subject in subjects {
        for action in [Action::Publish, Action::Subscribe] {
            receipts.push(
                denied(
                    address,
                    Role::Untrusted,
                    action,
                    subject,
                    if subject.starts_with("$KV.") {
                        Some(&store)
                    } else {
                        None
                    },
                )
                .await?,
            );
        }
    }
    let other_worker = WorkerId::new("role-other-worker")?;
    let other_dispatch = subjects::worker_dispatch(ProviderKind::DarwinVm, &other_worker);
    for subject in ["sandbox.worker.authority.role-other-worker", other_dispatch.as_str()] {
        for action in [Action::Publish, Action::Subscribe] {
            receipts.push(denied(address, Role::Worker, action, subject, None).await?);
        }
    }
    store
        .purge("role-proof")
        .await
        .map_err(|_| anyhow::anyhow!("NATS protected probe cleanup failed"))?;
    Ok(
        json!({"schema":"native-nats-role-preflight-v1", "harness_pid":std::process::id(), "anonymous_authentication_rejected":true, "wrong_credentials_rejected":true, "probes":receipts, "shared_trusted_inboxes":true, "per_service_inbox_isolation":false, "deployed_tls_qualification":false}),
    )
}

fn permission(line: &str) -> Result<Option<Frame>> {
    for (prefix, action) in [
        ("-ERR 'Permissions Violation for Publish to \"", Action::Publish),
        ("-ERR 'Permissions Violation for Subscription to \"", Action::Subscribe),
    ] {
        if let Some(subject) = line.strip_prefix(prefix).and_then(|rest| rest.strip_suffix("\"'")) {
            ensure!(
                !subject.is_empty() && !subject.contains('"') && !subject.chars().any(char::is_whitespace),
                "invalid NATS permission frame"
            );
            return Ok(Some(Frame::PermissionDenied {
                action,
                subject: subject.to_owned(),
            }));
        }
    }
    Ok(None)
}

pub(super) fn validate_parser() -> Result<()> {
    let request = header::parse("$KV.sandbox-api-keys.role-proof 1 _INBOX.fixture.puback 7")
        .context("MSG optional reply parser contract failed")?;
    ensure!(
        request.reply.is_some() && request.payload_size == 7,
        "MSG optional reply parser contract failed"
    );
    let core = header::parse("sandbox.probe 1 7").context("MSG core parser contract failed")?;
    ensure!(
        core.reply.is_none() && core.payload_size == 7,
        "MSG core parser contract failed"
    );
    ensure!(
        header::parse("sandbox.probe 1 _INBOX.fixture 4096").is_ok(),
        "MSG payload boundary was rejected"
    );
    for invalid in [
        "sandbox.probe 2 _INBOX.fixture 7",
        "sandbox.probe 1 _INBOX.* 7",
        "sandbox.probe 1  7",
        "sandbox.probe 1 4097",
        "sandbox.probe 1 -1",
        "sandbox.probe 1 reply 7 extra",
    ] {
        ensure!(header::parse(invalid).is_err(), "MSG parser accepted an invalid header");
    }
    ensure!(
        permission("-ERR 'Permissions Violation for Publish to \"sandbox.probe\"'")?
            == Some(Frame::PermissionDenied {
                action: Action::Publish,
                subject: "sandbox.probe".to_owned()
            }),
        "publish permission parser contract failed"
    );
    ensure!(
        permission("-ERR 'Permissions Violation for Subscription to \"sandbox.probe\"'")?
            == Some(Frame::PermissionDenied {
                action: Action::Subscribe,
                subject: "sandbox.probe".to_owned()
            }),
        "subscription permission parser contract failed"
    );
    for invalid in [
        "Permissions Violation for Publish to \"sandbox.probe\"",
        "-ERR 'Permissions Violation for Publish to \"sandbox.probe\"' trailing",
        "-ERR 'Authorization Violation'",
        "-ERR 'permissions violation for Publish to \"sandbox.probe\"'",
    ] {
        ensure!(
            permission(invalid)?.is_none(),
            "permission parser accepted a noncanonical frame"
        );
    }
    ensure!(
        permission("-ERR 'Permissions Violation for Publish to \"\"'").is_err(),
        "permission parser accepted an empty subject"
    );
    Ok(())
}

fn protected_subjects() -> [&'static str; 9] {
    [
        "sandbox.provider.darwin_vm.run_command.role-proof",
        "sandbox.provider.darwin_vm.terminal.role-proof",
        "sandbox.worker.heartbeat.darwin_vm.role-proof",
        "$KV.sandbox-api-keys.role-proof",
        "$JS.API.STREAM.INFO.KV_sandbox-api-keys",
        "sandbox.audit.credentials",
        "sandbox.audit.credentials.event",
        "sandbox.terminal.out.role-proof",
        "_INBOX.role-proof",
    ]
}

#[cfg(test)]
#[path = "nats_role_wire/tests.rs"]
mod regression_tests;
