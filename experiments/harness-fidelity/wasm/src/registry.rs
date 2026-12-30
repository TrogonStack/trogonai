//! JetStream supplies protected history and original artifacts. Only the
//! guest selects a revision, proposes a transition and opens a session.
use crate::plan::{self, Registration};
#[cfg(feature = "hosted")]
use crate::{Input, ROOT, authority, execute, identity, trogon::trial::host_io};
use agent::__buffa::oneof::{agent_event::Event, agent_revision::Source};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::Message;
use ed25519_dalek::VerifyingKey;
#[cfg(feature = "hosted")]
use serde::Deserialize;
use serde_json::{Value, json};
use trogon_session_plan::{AgentRegistryEvent, AgentRegistryState, wire::agent};

#[cfg(feature = "hosted")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    agent: String,
    count: u64,
    position: Option<u64>,
    artifact: String,
    action: Action,
}

#[cfg(feature = "hosted")]
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Register {
        registration: Registration,
        proposal: Option<String>,
    },
    Resolve {
        revision: Option<u64>,
    },
    Launch {
        revision: u64,
        configuration: String,
        plan: Option<String>,
        checkpoint: Option<String>,
        receipt: Option<String>,
    },
}

pub(super) fn verifier(id: &str) -> Result<VerifyingKey> {
    ensure!(id.len() <= 128, "agent id too long");
    let encoded = id
        .strip_prefix("did:key:z")
        .context("expected an Ed25519 did:key")?;
    let tagged = bs58::decode(encoded).into_vec()?;
    let bytes: &[u8; 32] = tagged
        .strip_prefix(&[0xed, 1])
        .context("expected Ed25519")?
        .try_into()?;
    let key = VerifyingKey::from_bytes(bytes).map_err(|_| anyhow::anyhow!("invalid public key"))?;
    ensure!(
        !key.is_weak() && bs58::encode(&tagged).into_string() == encoded,
        "invalid identity"
    );
    Ok(key)
}

fn public_key(id: &str) -> Result<agent::Ed25519PublicJwk> {
    Ok(agent::Ed25519PublicJwk {
        x: URL_SAFE_NO_PAD.encode(verifier(id)?.as_bytes()),
    })
}

fn unpack<T: Message>(value: &str) -> Result<T> {
    let message = T::decode_from_slice(&hex::decode(value)?)?;
    ensure!(
        hex::encode(message.encode_to_vec()) == value,
        "invalid registry encoding"
    );
    Ok(message)
}

#[cfg(test)]
fn load(id: &str, events: &[String]) -> Result<AgentRegistryState> {
    fold(
        id,
        events.len() as u64,
        events
            .iter()
            .map(|event| URL_SAFE_NO_PAD.encode(hex::decode(event).unwrap())),
    )
}

fn fold(
    id: &str,
    count: u64,
    mut events: impl Iterator<Item = String>,
) -> Result<AgentRegistryState> {
    use trogon_session_plan::{
        DEFAULT_MAX_AGENT_REVISION_EVENTS, MAX_AGENT_EVENT_BYTES, MAX_AGENT_HISTORY_BYTES,
    };
    ensure!(
        count <= DEFAULT_MAX_AGENT_REVISION_EVENTS,
        "history count limit"
    );
    let mut total = 0;
    let key = public_key(id)?;
    let mut state = AgentRegistryState::default();
    for _ in 0..count {
        let encoded = events.next().context("truncated history")?;
        ensure!(
            encoded.len() <= (MAX_AGENT_EVENT_BYTES + 4).div_ceil(3) * 4,
            "event size limit"
        );
        let bytes = URL_SAFE_NO_PAD.decode(encoded)?;
        // AgentEvent wraps the stored event with a one-byte field tag and
        // a canonical length varint. Storage bounds apply to the inner bytes.
        ensure!(bytes.len() <= MAX_AGENT_EVENT_BYTES + 4, "event size limit");
        let event = agent::AgentEvent::decode_from_slice(&bytes)?;
        ensure!(event.encode_to_vec() == bytes, "invalid event encoding");
        let header = bytes
            .iter()
            .skip(1)
            .position(|b| *b < 128)
            .context("invalid event length")?
            + 2;
        let size = bytes.len() - header;
        ensure!(size <= MAX_AGENT_EVENT_BYTES, "event size limit");
        total += size;
        ensure!(total <= MAX_AGENT_HISTORY_BYTES, "history size limit");
        if let Some(Event::AgentProvisioned(genesis)) = &event.event {
            ensure!(
                genesis.parent == plan::PROJECT
                    && genesis.agent_id == id
                    && genesis.public_identity_key.as_option() == Some(&key),
                "registry owner mismatch"
            );
        }
        state = state.apply(&AgentRegistryEvent(event))?;
    }
    ensure!(events.next().is_none(), "excess history");
    state.validate()?;
    if let Some(current) = state.present() {
        ensure!(
            current.lifecycle.as_known() == Some(agent::AgentLifecycle::Active),
            "agent is not active"
        );
    }
    Ok(state)
}

fn select(state: &AgentRegistryState, revision: Option<u64>) -> Result<&agent::AgentRevisionRef> {
    let agent = state.present().context("unknown agent")?;
    let number = revision.unwrap_or(agent.revisions.len() as u64);
    agent
        .revisions
        .get(&number)
        .and_then(|r| r.reference.as_option())
        .context("unknown revision")
}

fn register(
    state: AgentRegistryState,
    id: &str,
    artifact: &str,
    reg: Registration,
    proposal: Option<String>,
) -> Result<Value> {
    ensure!(
        !reg.agent.trim().is_empty()
            && reg.agent.len() <= 128
            && !reg.agent.chars().any(char::is_control),
        "invalid display name"
    );
    let stored = plan::configuration(reg.settings, artifact)?;
    let configuration = agent::AgentConfigurationRef {
        configuration_digest: stored.configuration_digest.clone(),
    };
    let reference = agent::AgentRevisionRef {
        agent_id: id.into(),
        revision_number: reg.revision,
        configuration: configuration.clone().into(),
    };
    let transition = if state.is_missing() {
        ensure!(proposal.is_none(), "genesis cannot activate a proposal");
        Event::AgentProvisioned(Box::new(agent::AgentProvisioned {
            agent_id: id.into(),
            parent: plan::PROJECT.into(),
            display_name: reg.agent,
            public_identity_key: public_key(id)?.into(),
            revision: reg.revision,
            configuration_ref: configuration.into(),
            ..Default::default()
        }))
    } else {
        let previous = select(&state, None)?;
        let proposal = proposal.context("activation requires an approved proposal id")?;
        ensure!(
            !proposal.trim().is_empty()
                && proposal.len() <= 128
                && !proposal.chars().any(char::is_control),
            "invalid proposal id"
        );
        Event::AgentRevisionActivated(Box::new(agent::AgentRevisionActivated {
            previous_revision: previous.clone().into(),
            revision: agent::AgentRevision {
                reference: reference.clone().into(),
                source: Some(Source::ProposalId(proposal)),
                fork_origin: None,
            }
            .into(),
        }))
    };
    let event = AgentRegistryEvent(agent::AgentEvent {
        event: Some(transition),
    });
    let updated = state.apply(&event)?;
    updated.validate()?;
    ensure!(
        select(&updated, None)? == &reference,
        "invalid new revision"
    );
    Ok(
        json!({"event":hex::encode(event.0.encode_to_vec()),"artifact":hex::encode(stored.encode_to_vec()),"revision":reg.revision}),
    )
}

#[cfg(feature = "hosted")]
pub fn run(data: &str) -> Result<Value> {
    let envelope: authority::Envelope = serde_json::from_str(data)?;
    let Request {
        agent,
        count,
        position,
        artifact,
        action,
    } = serde_json::from_str(&envelope.request)?;
    ensure!(
        matches!((count, position), (0, None))
            || (count > 0 && position.is_some_and(|p| p >= count)),
        "invalid history position"
    );
    let op = match &action {
        Action::Register { .. } if count == 0 => "provision",
        Action::Register { .. } => "activate",
        Action::Resolve { .. } => "resolve",
        Action::Launch { .. } => "launch",
    };
    envelope.authorize(&agent, &artifact, op)?;
    let state = fold(&agent, count, std::iter::from_fn(host_io::next_event))?;
    authority::check()?;
    let result = match action {
        Action::Register {
            registration,
            proposal,
        } => register(state, &agent, &artifact, registration, proposal),
        Action::Resolve { revision } => {
            let reference = select(&state, revision)?;
            let config = reference
                .configuration
                .as_option()
                .context("missing configuration")?;
            Ok(
                json!({"reference":hex::encode(config.encode_to_vec()),"revision":reference.revision_number}),
            )
        }
        Action::Launch {
            revision,
            configuration,
            plan,
            checkpoint,
            receipt,
        } => {
            let current = select(&state, None)?;
            let selected = select(&state, Some(revision))?;
            ensure!(
                checkpoint.is_some() || selected == current,
                "new sessions require the current revision"
            );
            let stored: agent::StoredAgentConfiguration = unpack(&configuration)?;
            let registration = Registration::from_history(selected, stored, &artifact)?;
            let plan = match plan {
                Some(plan) if checkpoint.is_some() && receipt.is_some() => plan,
                None if checkpoint.is_none() && receipt.is_none() => hex::encode(plan::encode(
                    &registration,
                    identity().as_str(),
                    ROOT,
                    &artifact,
                )?),
                _ => bail!("incomplete registered restart"),
            };
            futures_executor::block_on(execute(Input {
                registration,
                plan,
                checkpoint,
                receipt,
                case: "edit".into(),
                artifact,
            }))
        }
    };
    authority::check()?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "did:key:z6MktwupdmLXVVqTzCw4i46r4uGyosGXRnR3XjN4Zq7oMMsw";

    #[test]
    fn only_active_project_history_can_supply_an_identity() -> Result<()> {
        let reg: Registration = serde_json::from_str(include_str!("../hybrid.json"))?;
        let change = register(
            AgentRegistryState::default(),
            ID,
            &"ab".repeat(32),
            reg,
            None,
        )?;
        let genesis = change["event"]
            .as_str()
            .context("missing event")?
            .to_owned();
        let history = load(ID, std::slice::from_ref(&genesis))?;
        assert_eq!(select(&history, None)?.revision_number, 1);
        let archived = agent::AgentEvent {
            event: Some(Event::AgentArchived(Box::new(agent::AgentArchived {
                agent_id: ID.into(),
            }))),
        };
        assert!(
            load(
                ID,
                &[genesis.clone(), hex::encode(archived.encode_to_vec())]
            )
            .is_err()
        );
        for field in ["key", "project", "identity"] {
            let mut event: agent::AgentEvent = unpack(&genesis)?;
            let Some(Event::AgentProvisioned(provisioned)) = &mut event.event else {
                bail!("expected genesis")
            };
            match field {
                "key" => provisioned
                    .public_identity_key
                    .get_or_insert_default()
                    .x
                    .clear(),
                "project" => provisioned.parent = "another".into(),
                _ => provisioned.agent_id = "another".into(),
            }
            assert!(load(ID, &[hex::encode(event.encode_to_vec())]).is_err());
        }
        Ok(())
    }

    #[test]
    fn inline_inputs_cannot_claim_an_owner_identity() -> Result<()> {
        let mut value: Value = serde_json::from_str(include_str!("../hybrid.json"))?;
        value["agent"] = json!(ID);
        assert!(serde_json::from_value::<Registration>(value).is_err());
        let mut weak = vec![0xed, 1];
        weak.extend_from_slice(&[0; 32]);
        assert!(public_key(&format!("did:key:z{}", bs58::encode(weak).into_string())).is_err());
        assert!(public_key("editor").is_err());
        Ok(())
    }
}
