use anyhow::Result;
use prost::Message;
use sha2::{Digest, Sha256};
use trogon_verification::{
    Project, Stored,
    wire::{Decision, Fact, ObjectPin, RegisterProject, ReplacePolicy, Work, decision::Outcome, fact::Value},
};

fn decision(prefix: &[Stored], id: &str, version: u64, outcome: Option<Outcome>) -> Decision {
    Decision {
        schema: 1,
        project: "demo".into(),
        id: id.into(),
        kind: "project".into(),
        key: "scope".into(),
        actor: "owner".into(),
        role: "owner".into(),
        intent: Sha256::digest(id).to_vec(),
        expected_version: version - 1,
        version,
        position: prefix.len() as u64 + 1,
        previous_sequence: prefix.last().map_or(0, |row| row.sequence),
        previous_digest: prefix
            .last()
            .map_or_else(Vec::new, |row| Sha256::digest(&row.bytes).to_vec()),
        decided_at: 100,
        correlation: "policy".into(),
        cause: "review".into(),
        outcome,
        ..Default::default()
    }
}

fn row(record: &Decision) -> Stored {
    let (kind, key) = if matches!(record.outcome, Some(Outcome::Refused(_))) {
        ("result", &record.id)
    } else {
        (record.kind.as_str(), &record.key)
    };
    Stored {
        kind: kind.into(),
        key: key.clone(),
        sequence: record.position * 3,
        bytes: record.encode_to_vec(),
    }
}

fn accepted(value: Value) -> Option<Outcome> {
    Some(Outcome::Accepted(Box::new(Fact { value: Some(value) })))
}

fn registered() -> Stored {
    let register = Value::ProjectRegistered(RegisterProject {
        name: "demo".into(),
        source_scope: "scheduler".into(),
        policy: "initial".into(),
    });
    row(&decision(&[], "register", 1, accepted(register)))
}

#[test]
fn refusal_advances_only_the_project_feed_and_cannot_carry_effects() -> Result<()> {
    let mut history = vec![registered()];
    let refusal = decision(
        &history,
        "duplicate",
        1,
        Some(Outcome::Refused("version conflict".into())),
    );
    history.push(row(&refusal));
    let state = Project::replay("demo", &history)?;
    assert_eq!(
        (state.head, state.position, state.version("project", "scope")),
        (6, 2, 1)
    );
    assert_eq!(state.version("result", "duplicate"), 0);
    assert_eq!(state.receipts[1].refusal, "version conflict");
    assert!(state.receipts[1].event.is_empty());
    assert!(state.deliveries.is_empty());
    assert!(state.pins.is_empty());

    let replacement = Value::PolicyReplaced(ReplacePolicy {
        previous: "initial".into(),
        policy: "next".into(),
        reason: "reviewed".into(),
    });
    history.push(row(&decision(&history, "change", 2, accepted(replacement))));
    let restored = Project::replay("demo", &history)?;
    assert_eq!(restored.policy, "next");
    assert_eq!(restored.version("project", "scope"), 2);
    assert_eq!(restored.receipts[..2], state.receipts);

    for invalid in [
        Decision {
            version: 2,
            ..refusal.clone()
        },
        Decision {
            work: vec![Work::default()],
            ..refusal.clone()
        },
        Decision {
            pins: vec![ObjectPin::default()],
            ..refusal
        },
    ] {
        let Err(error) = Project::replay("demo", &[registered(), row(&invalid)]) else {
            anyhow::bail!("accepted refusal with an effect")
        };
        assert_eq!(error.to_string(), "invalid refusal");
    }
    Ok(())
}

#[test]
fn a_future_fact_blocks_replay_instead_of_exposing_the_known_prefix() -> Result<()> {
    #[derive(Message)]
    struct FutureFact {
        #[prost(string, tag = "100")]
        policy: String,
    }

    let mut history = vec![registered()];
    let mut stored = row(&decision(&history, "future", 2, None));
    // Decision.accepted is field 19. A newer writer adds a member to Fact.value.
    prost::encoding::message::encode(19, &FutureFact { policy: "next".into() }, &mut stored.bytes);
    let decoded = Decision::decode(stored.bytes.as_slice())?;
    assert!(matches!(decoded.outcome, Some(Outcome::Accepted(fact)) if fact.value.is_none()));
    assert_eq!(Project::replay("demo", &history)?.policy, "initial");
    history.push(stored);
    assert!(Project::replay("demo", &history).is_err());
    Ok(())
}
