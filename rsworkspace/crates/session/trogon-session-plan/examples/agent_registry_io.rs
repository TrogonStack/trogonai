//! Private stdin/stdout transport for a trusted registry owner. The caller holds
//! the writer capability and must admit commands before requesting an append.

use std::io::{self, BufRead, Read, Write};
use std::process::ExitCode;
use std::time::Duration;

use async_nats::jetstream;
use buffa::Message;
use serde::{Deserialize, Serialize};
use trogon_decider_runtime::StreamPosition;
use trogon_nats::{NatsConfig, connect_or_fail, constants::ENV_NATS_URL, test_support::JetStreamTestServer};
use trogon_session_plan::{
    AgentConfigurationArtifactStoreConfig, AgentRegistrationStorage, AgentRevisionHistoryConfig, MAX_AGENT_EVENT_BYTES,
    MAX_STORED_AGENT_CONFIGURATION_BYTES, provision_agent_configuration_artifact_stream,
    provision_agent_revision_history_stream,
};
use trogon_std::env::{ReadEnv, SystemEnv};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    History {
        agent: String,
    },
    Append {
        agent: String,
        #[serde(deserialize_with = "Option::deserialize")]
        position: Option<StreamPosition>,
        event: String,
        artifact: String,
    },
    Lookup {
        reference: String,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
enum Header {
    History {
        position: Option<StreamPosition>,
        count: usize,
    },
    Append {
        position: StreamPosition,
    },
    Lookup {
        artifact: String,
    },
    Refused {
        error: &'static str,
    },
}

fn decode<M: Message>(input: &str) -> Option<M> {
    let bytes = hex::decode(input).ok()?;
    let message = M::decode_from_slice(&bytes).ok()?;
    (hex::encode(message.encode_to_vec()) == input).then_some(message)
}

struct Bridge {
    js: jetstream::Context,
    revisions: AgentRevisionHistoryConfig,
    artifacts: AgentConfigurationArtifactStoreConfig,
}

impl Bridge {
    async fn configured() -> Option<Self> {
        let required = |name: &str| SystemEnv.var(name).ok().filter(|s| !s.trim().is_empty());
        required(ENV_NATS_URL)?;
        let replicas = required("AGENT_REGISTRY_REPLICAS")?.parse().ok()?;
        let revisions = AgentRevisionHistoryConfig::new(
            required("AGENT_REVISION_STREAM")?,
            required("AGENT_REVISION_PREFIX")?,
            replicas,
        )
        .ok()?;
        let artifacts = AgentConfigurationArtifactStoreConfig::new(
            required("AGENT_CONFIGURATION_STREAM")?,
            required("AGENT_CONFIGURATION_PREFIX")?,
            replicas,
        )
        .ok()?;
        let client = connect_or_fail(&NatsConfig::from_env(&SystemEnv), Duration::from_secs(10))
            .await
            .ok()?;
        Some(Self {
            js: jetstream::new(client),
            revisions,
            artifacts,
        })
    }

    async fn provision(&self) -> Option<()> {
        provision_agent_configuration_artifact_stream(&self.js, &self.artifacts)
            .await
            .ok()?;
        provision_agent_revision_history_stream(&self.js, &self.revisions)
            .await
            .ok()
    }

    async fn request(&self, line: &[u8]) -> Option<(Header, Vec<trogon_session_plan::wire::agent::AgentEvent>)> {
        let request = serde_json::from_slice::<Request>(line).ok()?;
        let storage = AgentRegistrationStorage::open(self.js.clone(), self.revisions.clone(), self.artifacts.clone())
            .await
            .ok()?;
        match request {
            Request::History { agent } => {
                let history = storage.history(&agent).await.ok()?;
                Some((
                    Header::History {
                        position: history.position,
                        count: history.events.len(),
                    },
                    history.events,
                ))
            }
            Request::Append {
                agent,
                position,
                event,
                artifact,
            } => {
                let position = storage
                    .append(&agent, position, decode(&event)?, &decode(&artifact)?)
                    .await
                    .ok()?;
                Some((Header::Append { position }, vec![]))
            }
            Request::Lookup { reference } => {
                let artifact = storage.lookup(&decode(&reference)?).await.ok()?;
                Some((
                    Header::Lookup {
                        artifact: hex::encode(artifact.encode_to_vec()),
                    },
                    vec![],
                ))
            }
        }
    }

    async fn serve(&self) -> io::Result<()> {
        let max_line = 2 * (MAX_AGENT_EVENT_BYTES + MAX_STORED_AGENT_CONFIGURATION_BYTES) + 4096;
        let mut input = io::stdin().lock();
        let mut output = io::stdout().lock();
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = input.by_ref().take(max_line as u64 + 1).read_until(b'\n', &mut line)?;
            if n == 0 {
                return Ok(());
            }
            let response = if n > max_line {
                if !line.ends_with(b"\n") {
                    input.skip_until(b'\n')?;
                }
                None
            } else {
                self.request(&line).await
            };
            let (header, events) = response.unwrap_or_else(|| {
                (
                    Header::Refused {
                        error: "registry request refused",
                    },
                    vec![],
                )
            });
            serde_json::to_writer(&mut output, &header)?;
            output.write_all(b"\n")?;
            for event in events {
                writeln!(output, "{}", hex::encode(event.encode_to_vec()))?;
            }
            output.flush()?;
        }
    }
}

async fn run() -> Option<()> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    if args.next().is_some() {
        return None;
    }
    let server;
    let bridge = match mode.as_deref() {
        None => Bridge::configured().await?,
        Some(arg) if arg == "--provision" => Bridge::configured().await?,
        Some(arg) if arg == "--test-server" => {
            server = JetStreamTestServer::start().await;
            Bridge {
                js: server.jetstream().await,
                revisions: AgentRevisionHistoryConfig::new("AGENT_REVISIONS", "test.agent.revisions", 1).ok()?,
                artifacts: AgentConfigurationArtifactStoreConfig::new("AGENT_CONFIGS", "test.agent.configs", 1).ok()?,
            }
        }
        _ => return None,
    };
    if mode.is_some() {
        bridge.provision().await?;
    }
    bridge.serve().await.ok()
}

#[tokio::main]
async fn main() -> ExitCode {
    if run().await.is_some() {
        ExitCode::SUCCESS
    } else {
        let _ = writeln!(io::stderr(), "registry transport unavailable");
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trogon_session_plan::wire::agent;

    #[test]
    fn empty_history_preserves_the_explicit_append_precondition() -> serde_json::Result<()> {
        let header = Header::History {
            position: None,
            count: 0,
        };
        assert_eq!(serde_json::to_string(&header)?, r#"{"position":null,"count":0}"#);
        Ok(())
    }

    #[test]
    fn transport_rejects_noncanonical_references() {
        let reference = agent::AgentConfigurationRef {
            configuration_digest: agent::Digest {
                algorithm: "sha256".into(),
                value: vec![0xab; 32],
            }
            .into(),
        };
        let wire = hex::encode(reference.encode_to_vec());
        assert_eq!(decode(&wire), Some(reference));
        for invalid in [wire.to_uppercase(), format!("{wire}{wire}"), format!("{wire}00")] {
            assert!(decode::<agent::AgentConfigurationRef>(&invalid).is_none());
        }
    }

    #[test]
    fn append_requires_an_explicit_precondition() {
        let parse = |suffix: &str| {
            serde_json::from_str::<Request>(&format!(
                r#"{{"op":"append","agent":"a","event":"00","artifact":"00"{suffix}}}"#
            ))
        };
        assert!(matches!(
            parse(r#","position":null"#),
            Ok(Request::Append { position: None, .. })
        ));
        assert!(matches!(
            parse(r#","position":4"#),
            Ok(Request::Append { position: Some(_), .. })
        ));
        for invalid in [
            "",
            r#","position":0"#,
            r#","position":-1"#,
            r#","position":1.5"#,
            r#","position":"1""#,
            r#","position":null,"position":1"#,
        ] {
            assert!(parse(invalid).is_err());
        }
    }
}
