use std::collections::BTreeSet;
use trogon_verification::{
    Context,
    proof::{Proofs, event_name, work},
    wire::{proof_command::Action, *},
};

#[derive(Default)]
struct Project {
    proofs: Proofs,
    now: u64,
    withdrawn: BTreeSet<String>,
    events: Vec<(String, String, String, ProofEvent)>,
}

impl Project {
    fn step(&mut self, kind: &str, key: &str, role: &str, actor: &str, action: Action) -> Result<&'static str, String> {
        let cmd = ProofCommand {
            revision: 1,
            action: Some(action),
        };
        let ctx = Context {
            actor,
            role,
            key,
            kind,
            now: self.now,
            withdrawn: &self.withdrawn,
            policy: "p1",
            command_id: "test",
        };
        let event = self.proofs.decide(&ctx, &cmd)?;
        self.proofs.apply(&ctx, &event)?;
        let name = event_name(&event)?;
        self.events.push((kind.into(), key.into(), actor.into(), event));
        Ok(name)
    }

    fn pending(&mut self) -> Result<&'static str, String> {
        let mut pending = self.proofs.pending(self.now, &self.withdrawn, "p1");
        assert_eq!(pending.len(), 1);
        let p = pending.pop().ok_or("missing processor work")?;
        self.step(
            p.kind,
            &p.key,
            p.role,
            p.role,
            p.command.action.ok_or("missing action")?,
        )
    }

    fn replay(&self) -> Result<Proofs, String> {
        let mut result = Proofs::default();
        for (kind, key, actor, event) in &self.events {
            let ctx = Context {
                actor,
                role: "reader",
                kind,
                key,
                now: u64::MAX,
                withdrawn: &self.withdrawn,
                policy: "replaced",
                command_id: "historical",
            };
            result.apply(&ctx, event)?;
        }
        Ok(result)
    }

    fn admit(&mut self, key: &str, requirements: Vec<ProofRequirement>) -> Result<(), String> {
        let proposal = ProposeClaim {
            manifest: "source".into(),
            objective: "deletion is terminal".into(),
            domain: "finite schedules".into(),
            requirements,
        };
        self.step("claim", key, "author", "author", Action::ProposeClaim(proposal))?;
        let approval = Action::AdmitClaim(AdmitClaim {
            manifest: "source".into(),
            policy: "p1".into(),
            allowance: 60,
            attempts: 2,
            rounds: 2,
            deadline: 100,
            rationale: "approved".into(),
        });
        assert!(self.step("claim", key, "reviewer", "author", approval.clone()).is_err());
        self.step("claim", key, "reviewer", "reviewer", approval)?;
        Ok(())
    }

    fn lease(&mut self) -> Result<(), String> {
        self.admit("rule", vec![requirement("model")])?;
        assert_eq!(self.pending()?, "WorkAuthorized");
        let event = &self.events.last().ok_or("missing authorization")?.3;
        let intents = work(event);
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].operation, "model");
        self.proofs = self.replay()?;
        assert_eq!(self.pending()?, "TaskOffered");
        self.step("task", "model", "contributor", "worker", take())?;
        Ok(())
    }

    fn submitted(&mut self) -> Result<(), String> {
        self.lease()?;
        self.step("task", "model", "contributor", "worker", submit(1))?;
        assert!(
            self.step("task", "model", "coordinator", "scheduler", authorize("x", "worker", 1))
                .is_err()
        );
        self.step(
            "task",
            "model",
            "coordinator",
            "scheduler",
            authorize("x", "checker", 1),
        )?;
        assert_eq!(self.pending()?, "CheckRequested");
        Ok(())
    }

    fn accepted(&mut self) -> Result<(), String> {
        self.submitted()?;
        self.step("check", "x", "verifier", "checker", Action::RecordSupport(support()))?;
        assert_eq!(self.pending()?, "TaskConcluded");
        assert!(self.step("claim", "rule", "reviewer", "worker", accept()).is_err());
        assert!(self.step("claim", "rule", "reviewer", "checker", accept()).is_err());
        self.step("claim", "rule", "reviewer", "reviewer", accept())?;
        Ok(())
    }
}

fn requirement(task: &str) -> ProofRequirement {
    ProofRequirement {
        obligation: task.into(),
        task: task.into(),
        package: "package".into(),
        method: "tlc".into(),
        inventory: vec!["invariant".into()],
        controls: vec!["mutation".into()],
        slots: vec!["primary".into()],
        allocation: 40,
        ambiguous: false,
    }
}
fn take() -> Action {
    Action::TakeTask(TakeTask { duration: 10 })
}
fn submit(generation: u64) -> Action {
    Action::SubmitWork(SubmitWork {
        generation,
        package: "package".into(),
        artifact: "artifact".into(),
    })
}
fn authorize(check: &str, verifier: &str, round: u32) -> Action {
    Action::AuthorizeCheck(AuthorizeCheck {
        slot: "primary".into(),
        check: check.into(),
        round,
        verifier: verifier.into(),
        deadline: 20 * u64::from(round),
    })
}
fn support() -> RecordSupport {
    RecordSupport {
        receipt: "receipt".into(),
        artifact: "artifact".into(),
        manifest: "source".into(),
        method: "tlc".into(),
        inventory: vec!["invariant".into()],
        controls: vec!["mutation".into()],
    }
}
fn accept() -> Action {
    Action::AcceptClaim(AcceptClaim {
        decision: "decision".into(),
        route: String::new(),
        receipts: vec!["receipt".into()],
    })
}
fn publish() -> Action {
    Action::PublishGuarantee(PublishGuarantee {
        decision: "decision".into(),
        publication: "internal".into(),
        approval: "signed".into(),
    })
}

#[test]
fn accepted_requires_explicit_publication_and_surviving_evidence() -> Result<(), String> {
    let mut p = Project::default();
    p.accepted()?;
    assert!(!p.proofs.published("rule", &p.withdrawn, "p1"));
    p.withdrawn.insert("receipt".into());
    assert!(p.step("claim", "rule", "reviewer", "reviewer", publish()).is_err());
    let mut p = Project::default();
    p.accepted()?;
    assert!(p.step("claim", "rule", "reviewer", "worker", publish()).is_err());
    p.step("claim", "rule", "reviewer", "reviewer", publish())?;
    assert!(p.proofs.published("rule", &p.withdrawn, "p1"));
    assert!(!p.proofs.published("rule", &p.withdrawn, "p2"));
    for reference in ["source", "checker", "receipt", "package", "signed", "artifact"] {
        p.withdrawn = BTreeSet::from([reference.into()]);
        let restored = p.replay()?;
        assert!(!restored.published("rule", &p.withdrawn, "p1"));
        assert_eq!(restored.evidence("rule"), BTreeSet::from(["receipt".to_owned()]));
    }
    Ok(())
}

#[test]
fn reservation_and_clarification_are_scoped_to_the_requirement() -> Result<(), String> {
    let mut p = Project::default();
    let mut ambiguous = requirement("ambiguous");
    ambiguous.ambiguous = true;
    p.admit("rule", vec![requirement("model"), ambiguous])?;
    assert_eq!(p.proofs.pending(0, &p.withdrawn, "p1").len(), 2);
    let reserve = |s: &str| Action::AuthorizeWork(AuthorizeWork { obligation: s.into() });
    assert!(
        p.step("claim", "rule", "resolver", "bot", reserve("ambiguous"))
            .is_err()
    );
    p.step("claim", "rule", "resolver", "bot", reserve("model"))?;
    assert!(p.step("claim", "rule", "resolver", "bot", reserve("model")).is_err());
    p.step(
        "claim",
        "rule",
        "resolver",
        "bot",
        Action::RequestPolicyDecision(RequestPolicyDecision {
            question: "q".into(),
            obligations: vec!["ambiguous".into()],
            examples: "example".into(),
        }),
    )?;
    p.step(
        "claim",
        "rule",
        "domain-expert",
        "expert",
        Action::RecordPolicyDecision(RecordPolicyDecision {
            question: "q".into(),
            interpretation: "clarified".into(),
            requires_revision: false,
            rationale: "review".into(),
        }),
    )?;
    assert!(
        p.step("claim", "rule", "resolver", "bot", reserve("ambiguous"))
            .is_err()
    );
    assert_eq!(p.pending()?, "TaskOffered");
    assert!(p.proofs.pending(0, &p.withdrawn, "p1").is_empty());
    Ok(())
}

#[test]
fn renewal_fences_old_timer_and_expiry_fences_old_holder() -> Result<(), String> {
    let mut p = Project::default();
    p.lease()?;
    assert!(p.step("task", "model", "contributor", "other", take()).is_err());
    p.step(
        "task",
        "model",
        "contributor",
        "worker",
        Action::RenewLease(RenewLease {
            generation: 1,
            expires_at: 15,
        }),
    )?;
    p.now = 10;
    assert!(
        p.step(
            "task",
            "model",
            "coordinator",
            "timer",
            Action::ExpireLease(ExpireLease {
                generation: 1,
                expires_at: 10
            })
        )
        .is_err()
    );
    p.now = 15;
    assert!(p.step("task", "model", "contributor", "worker", submit(1)).is_err());
    assert_eq!(p.pending()?, "TaskLeaseExpired");
    p.step("task", "model", "contributor", "other", take())?;
    assert!(p.step("task", "model", "contributor", "worker", submit(1)).is_err());
    assert!(p.step("task", "model", "contributor", "other", submit(1)).is_err());
    p.step("task", "model", "contributor", "other", submit(2))?;
    Ok(())
}

#[test]
fn verifier_retry_keeps_submission_and_does_not_omit_controls() -> Result<(), String> {
    let mut p = Project::default();
    p.submitted()?;
    let grant = authorize("y", "checker", 2);
    assert!(p.step("task", "model", "coordinator", "worker", grant.clone()).is_err());
    p.now = 20;
    assert!(
        p.step("check", "x", "verifier", "checker", Action::RecordSupport(support()))
            .is_err()
    );
    assert_eq!(p.pending()?, "CheckInterrupted");
    p.step("task", "model", "coordinator", "worker", grant)?;
    assert_eq!(p.pending()?, "CheckRequested");
    assert!(
        p.step("check", "y", "verifier", "worker", Action::RecordSupport(support()))
            .is_err()
    );
    for bad in [
        RecordSupport {
            inventory: vec![],
            ..support()
        },
        RecordSupport {
            controls: vec![],
            ..support()
        },
        RecordSupport {
            artifact: "wrong".into(),
            ..support()
        },
    ] {
        assert!(
            p.step("check", "y", "verifier", "checker", Action::RecordSupport(bad))
                .is_err()
        );
    }
    p.step("check", "y", "verifier", "checker", Action::RecordSupport(support()))?;
    assert!(
        p.step("check", "y", "verifier", "checker", Action::RecordSupport(support()))
            .is_err()
    );
    assert_eq!(p.pending()?, "TaskConcluded");
    assert_eq!(p.proofs.evidence("rule"), BTreeSet::from(["receipt".into()]));
    Ok(())
}

#[test]
fn a_control_witness_cannot_refute_the_subject_and_a_real_witness_cannot_be_waived() -> Result<(), String> {
    let mut p = Project::default();
    p.submitted()?;
    let mut r = RecordRefutation {
        receipt: "receipt".into(),
        artifact: "artifact".into(),
        manifest: "source".into(),
        witness: "trace".into(),
        clause: "mutation".into(),
    };
    assert!(
        p.step("check", "x", "verifier", "checker", Action::RecordRefutation(r.clone()))
            .is_err()
    );
    r.clause = "invariant".into();
    p.step("check", "x", "verifier", "checker", Action::RecordRefutation(r))?;
    assert_eq!(p.pending()?, "TaskConcluded");
    let exception = Action::WaiveClaim(WaiveClaim {
        unmet: vec!["model".into()],
        exception: "cost".into(),
        rationale: "too expensive".into(),
    });
    assert!(p.step("claim", "rule", "reviewer", "reviewer", exception).is_err());
    assert!(p.step("claim", "rule", "reviewer", "reviewer", accept()).is_err());
    p.step(
        "claim",
        "rule",
        "reviewer",
        "reviewer",
        Action::RefuteClaim(RefuteClaim {
            decision: "negative".into(),
            witness: "trace".into(),
            clause: "invariant".into(),
        }),
    )?;
    assert!(p.step("claim", "rule", "reviewer", "reviewer", publish()).is_err());
    Ok(())
}

#[test]
fn child_pin_changes_invalidate_the_parent_and_cycles_fail() -> Result<(), String> {
    let mut p = Project::default();
    p.accepted()?;
    p.admit("parent", vec![requirement("alternate")])?;
    let split = |child: &str| {
        Action::ProposeDecomposition(ProposeDecomposition {
            route: "split".into(),
            argument: "lemma".into(),
            children: vec![ProofDependency {
                claim: child.into(),
                revision: 1,
                manifest: "source".into(),
                decision: "decision".into(),
                binding: "bind".into(),
            }],
        })
    };
    p.step("claim", "parent", "author", "author", split("rule"))?;
    p.step(
        "claim",
        "parent",
        "reviewer",
        "reviewer",
        Action::AdoptDecomposition(AdoptDecomposition {
            route: "split".into(),
            argument: "lemma".into(),
            implication: "checked".into(),
        }),
    )?;
    p.step(
        "claim",
        "parent",
        "reviewer",
        "reviewer",
        Action::AcceptClaim(AcceptClaim {
            decision: "parent-decision".into(),
            route: "split".into(),
            receipts: vec!["checked".into(), "bind".into(), "decision".into()],
        }),
    )?;
    p.step(
        "claim",
        "parent",
        "reviewer",
        "reviewer",
        Action::PublishGuarantee(PublishGuarantee {
            decision: "parent-decision".into(),
            publication: "parent-pub".into(),
            approval: "signed".into(),
        }),
    )?;
    assert!(p.proofs.published("parent", &p.withdrawn, "p1"));
    assert!(!p.proofs.published("parent", &BTreeSet::from(["receipt".into()]), "p1"));
    p.step(
        "claim",
        "rule",
        "impact-processor",
        "bot",
        Action::RequireReview(RequireReview {
            issue: "conflict".into(),
            references: vec!["receipt".into()],
            reason: "counterevidence".into(),
        }),
    )?;
    assert!(!p.proofs.published("parent", &p.withdrawn, "p1"));
    let mut q = Project::default();
    q.admit("one", vec![requirement("a")])?;
    q.admit("two", vec![requirement("b")])?;
    q.step("claim", "one", "author", "author", split("two"))?;
    assert!(q.step("claim", "two", "author", "author", split("one")).is_err());
    Ok(())
}

#[test]
fn projection_keeps_historical_verdict_and_recomputes_eligibility() -> Result<(), String> {
    let mut p = Project::default();
    p.accepted()?;
    p.step("claim", "rule", "reviewer", "reviewer", publish())?;
    let render = |denied| serde_json::to_value(p.proofs.view(100, denied, "p1")).map_err(|e| e.to_string());
    let current = render(&p.withdrawn)?;
    assert_eq!(current["claims"]["rule"]["reusable"], true);
    assert_eq!(current["claims"]["rule"]["remaining"], 20);
    let withdrawn = render(&BTreeSet::from(["receipt".into()]))?;
    assert_eq!(withdrawn["claims"]["rule"]["reusable"], false);
    assert_eq!(withdrawn["tasks"]["model"]["status"], "supported");
    assert_eq!(withdrawn["checks"]["x"]["status"], "supported");
    Ok(())
}
