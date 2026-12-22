use super::*;
use crate::wire::{lifecycle_command::Action as LifecycleAction, proof_event::Fact as ProofFact};

fn prepare(state: &Project, key: &str, action: Action) -> Result<Decision> {
    let (kind, role) = crate::owner(&action)?;
    let actor = Principal {
        project: "example",
        actor: role,
        role,
    };
    let command = Command {
        project: actor.project.into(),
        id: format!("command-{}", state.position + 1),
        kind: kind.into(),
        key: key.into(),
        expected_version: state.version(kind, key),
        cause: "test".into(),
        correlation: "removal".into(),
        action: Some(action),
        ..Default::default()
    };
    state.prepare(actor, &command, actor.admit(&command)?, 100)
}

fn record(decision: &Decision) -> Stored {
    let (kind, key) = subject(decision);
    Stored {
        sequence: decision.position,
        kind: kind.into(),
        key: key.into(),
        bytes: decision.encode_to_vec(),
    }
}

fn proof(action: A) -> Action {
    Action::Proof(ProofCommand {
        revision: 1,
        action: Some(action),
    })
}

#[test]
fn replay_rejects_held_claim_decisions() -> Result<()> {
    let register = Action::RegisterProject(RegisterProject {
        name: "example".into(),
        source_scope: "scheduler".into(),
        policy: "policy".into(),
    });
    let propose = proof(A::ProposeClaim(ProposeClaim {
        manifest: "source".into(),
        objective: "deletion is terminal".into(),
        domain: "one schedule".into(),
        requirements: vec![ProofRequirement {
            obligation: "removal".into(),
            task: "work".into(),
            package: "package".into(),
            method: "lean".into(),
            inventory: vec!["removal".into()],
            controls: vec!["mutation".into()],
            slots: vec!["primary".into()],
            allocation: 1,
            ambiguous: false,
        }],
    }));
    let finding = Action::Lifecycle(LifecycleCommand {
        action: Some(LifecycleAction::RecordFinding(RecordFinding {
            source_key: "unexpected-resume".into(),
            rule: "removal".into(),
            observation_ref: "observed".into(),
            assessment_ref: "credible".into(),
            target_id: "scheduler".into(),
            claim_id: "removal".into(),
            credible: true,
        })),
    });
    let mut rows = vec![];
    for (key, action) in [("scope", register), ("removal", propose), ("incident", finding)] {
        let state = Project::replay("example", &rows)?;
        let decision = prepare(&state, key, action)?;
        assert!(matches!(decision.outcome, Some(Outcome::Accepted(_))));
        rows.push(record(&decision));
    }
    let state = Project::replay("example", &rows)?;
    assert!(state.restrictions().contains("source"));
    let acceptance = AcceptClaim {
        decision: "decision".into(),
        receipts: vec!["receipt".into()],
        route: String::new(),
    };
    let publication = PublishGuarantee {
        decision: "decision".into(),
        publication: "publication".into(),
        approval: "approval".into(),
    };
    for (action, fact) in [
        (A::AcceptClaim(acceptance.clone()), ProofFact::ClaimAccepted(acceptance)),
        (
            A::PublishGuarantee(publication.clone()),
            ProofFact::GuaranteePublished(publication),
        ),
    ] {
        let mut decision = prepare(&state, "removal", proof(action))?;
        assert_eq!(
            decision.outcome,
            Some(Outcome::Refused("claim under investigation".into()))
        );
        let mut history = rows.clone();
        history.push(record(&decision));
        let refused = Project::replay("example", &history)?;
        assert_eq!(refused.version("claim", "removal"), state.version("claim", "removal"));

        decision.version += 1;
        decision.outcome = Some(Outcome::Accepted(Box::new(Fact {
            value: Some(Value::Proof(ProofEvent {
                revision: 1,
                fact: Some(fact),
            })),
        })));
        history[rows.len()] = record(&decision);
        let Err(error) = Project::replay("example", &history) else {
            bail!("accepted a held claim")
        };
        assert_eq!(error.to_string(), "claim under investigation");
    }
    Ok(())
}
