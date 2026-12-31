use std::collections::BTreeSet;
use trogon_verification::{
    Context,
    proof::{Proofs, event_name},
    wire::{proof_command::Action, *},
};

fn issue(proofs: &mut Proofs, key: &str, revision: u64, role: &str, action: Action) -> Result<&'static str, String> {
    let ctx = Context {
        key,
        kind: "claim",
        actor: role,
        role,
        policy: "policy",
        now: 1,
        withdrawn: &BTreeSet::new(),
        command_id: "test",
    };
    let event = proofs.decide(
        &ctx,
        &ProofCommand {
            revision,
            action: Some(action),
        },
    )?;
    proofs.apply(&ctx, &event)?;
    event_name(&event)
}

fn proposal(key: &str) -> ProposeClaim {
    ProposeClaim {
        manifest: key.into(),
        objective: "valid recovery".into(),
        domain: "single stream".into(),
        requirements: vec![ProofRequirement {
            obligation: "recovery".into(),
            task: key.into(),
            package: "package".into(),
            method: "lean".into(),
            inventory: vec!["law".into()],
            controls: vec!["mutation".into()],
            slots: vec!["primary".into()],
            allocation: 1,
            ambiguous: false,
        }],
    }
}

fn admission(manifest: &str) -> Action {
    Action::AdmitClaim(AdmitClaim {
        manifest: manifest.into(),
        policy: "policy".into(),
        allowance: 1,
        attempts: 1,
        rounds: 1,
        deadline: 100,
        rationale: "single attempt".into(),
    })
}

fn admit(proofs: &mut Proofs, key: &str) -> Result<(), String> {
    issue(proofs, key, 1, "author", Action::ProposeClaim(proposal(key)))?;
    issue(proofs, key, 1, "reviewer", admission(key))?;
    Ok(())
}

fn fund(proofs: &mut Proofs, revision: u64) -> Result<&'static str, String> {
    issue(
        proofs,
        "rule",
        revision,
        "resolver",
        Action::AuthorizeWork(AuthorizeWork {
            obligation: "recovery".into(),
        }),
    )
}

#[test]
fn stopping_a_claim_removes_available_funding_from_both_decision_and_dispatch() -> Result<(), String> {
    let mut proofs = Proofs::default();
    admit(&mut proofs, "rule")?;
    assert_eq!(proofs.pending(1, &BTreeSet::new(), "policy").len(), 1);
    issue(
        &mut proofs,
        "rule",
        1,
        "reviewer",
        Action::StopClaim(ProofReason {
            reason: "out of scope".into(),
        }),
    )?;
    assert_eq!(fund(&mut proofs, 1), Err("claim is closed or suspended".into()));
    assert!(proofs.pending(1, &BTreeSet::new(), "policy").is_empty());
    Ok(())
}

#[test]
fn an_expert_can_require_revision_and_fresh_admission_before_funding() -> Result<(), String> {
    let mut proofs = Proofs::default();
    admit(&mut proofs, "rule")?;
    issue(
        &mut proofs,
        "rule",
        1,
        "resolver",
        Action::RequestPolicyDecision(RequestPolicyDecision {
            question: "order".into(),
            obligations: vec!["recovery".into()],
            examples: "concurrent updates".into(),
        }),
    )?;
    issue(
        &mut proofs,
        "rule",
        1,
        "domain-expert",
        Action::RecordPolicyDecision(RecordPolicyDecision {
            question: "order".into(),
            interpretation: "preserve append order".into(),
            rationale: "changed scope".into(),
            requires_revision: true,
        }),
    )?;
    assert_eq!(fund(&mut proofs, 1), Err("claim is closed or suspended".into()));
    issue(
        &mut proofs,
        "rule",
        1,
        "author",
        Action::ReviseClaim(ReviseClaim {
            successor: Some(proposal("ordered")),
            reason: "include ordering".into(),
        }),
    )?;
    assert_eq!(fund(&mut proofs, 1), Err("wrong claim revision".into()));
    assert_eq!(fund(&mut proofs, 2), Err("claim lacks admission".into()));
    issue(&mut proofs, "rule", 2, "reviewer", admission("ordered"))?;
    assert_eq!(fund(&mut proofs, 2)?, "WorkAuthorized");
    Ok(())
}

#[test]
fn adopting_an_implication_cannot_supply_an_open_child_decision() -> Result<(), String> {
    let mut proofs = Proofs::default();
    admit(&mut proofs, "rule")?;
    admit(&mut proofs, "child")?;
    issue(
        &mut proofs,
        "rule",
        1,
        "author",
        Action::ProposeDecomposition(ProposeDecomposition {
            route: "split".into(),
            argument: "lemma".into(),
            children: vec![ProofDependency {
                claim: "child".into(),
                revision: 1,
                manifest: "child".into(),
                decision: "child-decision".into(),
                binding: "bind".into(),
            }],
        }),
    )?;
    issue(
        &mut proofs,
        "rule",
        1,
        "reviewer",
        Action::AdoptDecomposition(AdoptDecomposition {
            route: "split".into(),
            argument: "lemma".into(),
            implication: "checked".into(),
        }),
    )?;
    let accept = Action::AcceptClaim(AcceptClaim {
        decision: "parent-decision".into(),
        route: "split".into(),
        receipts: vec!["checked".into(), "bind".into(), "child-decision".into()],
    });
    assert_eq!(
        issue(&mut proofs, "rule", 1, "reviewer", accept),
        Err("missing child decision".into())
    );
    assert!(proofs.evidence("child").is_empty());
    assert!(
        proofs
            .pending(1, &BTreeSet::new(), "policy")
            .iter()
            .any(|pending| pending.key == "child")
    );
    Ok(())
}
