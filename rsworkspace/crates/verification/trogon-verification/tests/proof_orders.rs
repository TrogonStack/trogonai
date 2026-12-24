//! The local Hydro launcher supplies every merge of AB with CD on stdin.
//! Every funding order is paired with every expiry order, with a renewal between them.
//! This exercises the production projection and decision rules, outside the storage adapter.

use std::collections::BTreeSet;
use trogon_verification::{
    Context,
    proof::Proofs,
    wire::{proof_command::Action, proof_event::Fact, *},
};

static WITHDRAWN: BTreeSet<String> = BTreeSet::new();

#[derive(Default)]
struct History {
    proofs: Proofs,
    events: Vec<(Context<'static>, ProofEvent)>,
}

fn view(proofs: &Proofs, now: u64) -> Result<serde_json::Value, String> {
    serde_json::to_value(proofs.view(now, &WITHDRAWN, "policy")).map_err(|e| e.to_string())
}

impl History {
    fn issue(
        &mut self,
        now: u64,
        key: &'static str,
        role: &'static str,
        actor: &'static str,
        action: Action,
    ) -> Result<Fact, String> {
        let ctx = Context {
            key,
            role,
            actor,
            kind: if key == "rule" { "claim" } else { "task" },
            now,
            policy: "policy",
            withdrawn: &WITHDRAWN,
            command_id: "proof-order",
        };
        let event = self.proofs.decide(
            &ctx,
            &ProofCommand {
                revision: 1,
                action: Some(action),
            },
        )?;
        self.proofs.apply(&ctx, &event)?;
        let fact = event.fact.clone().ok_or("missing proof event")?;
        self.events.push((ctx, event));

        let mut replayed = Proofs::default();
        for (ctx, event) in &self.events {
            replayed.apply(ctx, event)?;
        }
        let pending = |proofs: &Proofs| {
            proofs
                .pending(now, &WITHDRAWN, "policy")
                .into_iter()
                .map(|p| (p.kind, p.key, p.role, p.command))
                .collect::<Vec<_>>()
        };
        assert_eq!(view(&self.proofs, now)?, view(&replayed, now)?);
        assert_eq!(pending(&self.proofs), pending(&replayed));
        Ok(fact)
    }

    fn admitted() -> Result<Self, String> {
        let mut history = Self::default();
        let requirements = ["lean", "hydro"].map(|name| ProofRequirement {
            obligation: name.into(),
            task: name.into(),
            package: "package".into(),
            method: name.into(),
            inventory: vec!["rule".into()],
            controls: vec!["mutation".into()],
            slots: vec!["primary".into()],
            allocation: 40,
            ambiguous: false,
        });
        let claim = ProposeClaim {
            manifest: "source".into(),
            objective: "removal is terminal".into(),
            domain: "schedules".into(),
            requirements: requirements.into(),
        };
        history.issue(0, "rule", "author", "author", Action::ProposeClaim(claim))?;
        let admission = AdmitClaim {
            manifest: "source".into(),
            policy: "policy".into(),
            allowance: 60,
            attempts: 2,
            rounds: 1,
            deadline: 3,
            rationale: "allow one slot".into(),
        };
        history.issue(0, "rule", "reviewer", "reviewer", Action::AdmitClaim(admission))?;
        Ok(history)
    }

    fn take(&mut self, now: u64, key: &'static str, holder: &'static str) -> Result<Fact, String> {
        self.issue(
            now,
            key,
            "contributor",
            holder,
            Action::TakeTask(TakeTask { duration: 1 }),
        )
    }

    fn fund_and_lease(&mut self, order: &str) -> Result<(&'static str, &'static str), String> {
        let funded = if order.starts_with('A') { "lean" } else { "hydro" };
        let holder = if order.find('B') < order.find('D') {
            "finch"
        } else {
            "wren"
        };
        for step in order.chars() {
            match step {
                'A' | 'C' => {
                    let task = if step == 'A' { "lean" } else { "hydro" };
                    let reserve = Action::AuthorizeWork(AuthorizeWork {
                        obligation: task.into(),
                    });
                    let result = self.issue(0, "rule", "resolver", "resolver", reserve);
                    if task != funded {
                        assert_eq!(result, Err("insufficient budget or duplicate grant".into()));
                        continue;
                    }
                    let Fact::WorkAuthorized(grant) = result? else {
                        return Err("funded slot was not authorized".into());
                    };
                    assert_eq!(grant.requirement.as_ref().map(|r| r.task.as_str()), Some(task));
                    let offer = Action::OfferTask(OfferTask { claim: "rule".into() });
                    assert_eq!(
                        self.issue(0, task, "dispatcher", "dispatcher", offer)?,
                        Fact::TaskOffered(grant)
                    );
                }
                'B' | 'D' => {
                    let actor = if step == 'B' { "finch" } else { "wren" };
                    let result = self.take(0, funded, actor);
                    if actor == holder {
                        assert_eq!(result?, lease(holder, 1, 1));
                    } else {
                        assert_eq!(result, Err("unavailable or exhausted task".into()));
                    }
                }
                _ => return Err("unknown funding action".into()),
            }
        }
        let projection = view(&self.proofs, 0)?;
        assert_eq!(projection["claims"]["rule"]["remaining"], 20);
        assert_eq!(projection["tasks"][funded]["status"], "leased");
        assert!(self.proofs.pending(0, &WITHDRAWN, "policy").is_empty());
        Ok((funded, holder))
    }

    fn expire_and_retake(&mut self, order: &str, task: &'static str, actor: &'static str) -> Result<(), String> {
        let renew = RenewLease {
            generation: 1,
            expires_at: 2,
        };
        assert_eq!(
            self.issue(0, task, "contributor", actor, Action::RenewLease(renew))?,
            Fact::TaskLeaseRenewed(renew)
        );

        let between_leases = |step| order.find('C') < order.find(step) && order.find(step) < order.find('D');
        for step in order.chars() {
            match step {
                'A' => {
                    let reason = if between_leases(step) {
                        "no active lease"
                    } else {
                        "lease expired or held by another attempt"
                    };
                    assert_eq!(
                        self.issue(2, task, "contributor", actor, Action::SubmitWork(submission(1))),
                        Err(reason.into())
                    );
                }
                'B' => {
                    let reason = if between_leases(step) {
                        "no lease to expire"
                    } else {
                        "stale or early expiry"
                    };
                    let old = ExpireLease {
                        generation: 1,
                        expires_at: 1,
                    };
                    assert_eq!(
                        self.issue(2, task, "coordinator", "timer", Action::ExpireLease(old)),
                        Err(reason.into())
                    );
                }
                'C' => {
                    let due = ExpireLease {
                        generation: 1,
                        expires_at: 2,
                    };
                    assert_eq!(
                        self.issue(2, task, "coordinator", "timer", Action::ExpireLease(due))?,
                        Fact::TaskLeaseExpired(due)
                    );
                }
                // Keep the same actor to isolate the generation check.
                'D' => assert_eq!(self.take(2, task, actor)?, lease(actor, 2, 3)),
                _ => return Err("unknown expiry action".into()),
            }
        }
        let valid = submission(2);
        assert_eq!(
            self.issue(2, task, "contributor", actor, Action::SubmitWork(valid.clone()))?,
            Fact::WorkSubmitted(valid)
        );
        let projection = view(&self.proofs, 2)?;
        assert_eq!(projection["tasks"][task]["generation"], 2);
        assert_eq!(projection["tasks"][task]["status"], "submitted");
        assert_eq!(self.events.len(), 9);
        Ok(())
    }
}

fn lease(holder: &str, generation: u64, expires_at: u64) -> Fact {
    Fact::TaskLeased(ProofLease {
        holder: holder.into(),
        generation,
        expires_at,
    })
}

fn submission(generation: u64) -> SubmitWork {
    SubmitWork {
        generation,
        package: "package".into(),
        artifact: "proof".into(),
    }
}

#[test]
#[ignore = "requires the local Hydro proof-order launcher"]
fn proof_orders() -> Result<(), String> {
    let input = std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())?;
    let orders: Vec<_> = input.lines().collect();
    assert_eq!(orders, ["ABCD", "ACBD", "ACDB", "CABD", "CADB", "CDAB"]);
    for funding in &orders {
        for expiry in &orders {
            let mut history = History::admitted()?;
            let (task, actor) = history.fund_and_lease(funding)?;
            history.expire_and_retake(expiry, task, actor)?;
        }
    }
    Ok(())
}
