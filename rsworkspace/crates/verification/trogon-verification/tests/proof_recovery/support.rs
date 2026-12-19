use super::*;
use std::time::Duration;
use tokio::task::JoinSet;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_verification::{Principal, Service, edge, jetstream::JetStreamJournal, owner};

pub(super) struct Rig {
    pub store: JetStreamJournal,
    server: JetStreamTestServer,
    writers: JoinSet<Result<()>>,
}

pub(super) struct Grant {
    subject: &'static str,
    connection: async_nats::Client,
}

impl Grant {
    pub async fn send(&self, command: &Command) -> Result<Receipt> {
        edge::request(&self.connection, self.subject, command).await
    }
}

impl Rig {
    pub async fn start(requirements: Vec<ProofRequirement>, allowance: u64) -> Result<Self> {
        let server = JetStreamTestServer::start().await;
        let store = JetStreamJournal::open(server.client().await, 1).await?;
        let rig = Rig {
            store,
            server,
            writers: JoinSet::new(),
        };
        let service = rig.reopen::<100>().await?;
        let register = Command {
            project: "proofs".into(),
            kind: "project".into(),
            id: "register".into(),
            key: "scope".into(),
            cause: "initial".into(),
            correlation: "rule".into(),
            action: Some(Action::RegisterProject(RegisterProject {
                name: "proofs".into(),
                source_scope: "scheduler".into(),
                policy: "policy".into(),
            })),
            ..Default::default()
        };
        let proposal = command(
            "propose",
            "rule",
            0,
            Proof::ProposeClaim(ProposeClaim {
                manifest: "source".into(),
                objective: "no resume after removal".into(),
                domain: "one schedule".into(),
                requirements,
            }),
        );
        let admission = command(
            "admit",
            "rule",
            1,
            Proof::AdmitClaim(AdmitClaim {
                manifest: "source".into(),
                policy: "policy".into(),
                allowance,
                attempts: 2,
                rounds: 2,
                deadline: 400,
                rationale: "bounded attempts".into(),
            }),
        );
        for (role, cmd) in [("owner", register), ("author", proposal), ("reviewer", admission)] {
            let receipt = service
                .submit(
                    Principal {
                        project: "proofs",
                        actor: role,
                        role,
                    },
                    &cmd,
                )
                .await?;
            assert!(receipt.refusal.is_empty(), "{}", receipt.refusal);
        }
        Ok(rig)
    }

    pub async fn reopen<const T: u64>(&self) -> Result<Service<JetStreamJournal>> {
        let store = JetStreamJournal::resume(self.server.client().await, 1, &self.store.incarnation()).await?;
        Ok(Service::with_clock(store, || Ok(T)))
    }

    pub async fn bind<const T: u64>(&mut self, actor: &'static str, role: &'static str) -> Result<Grant> {
        let service = self.reopen::<T>().await?;
        let writer = self.server.client().await;
        let principal = Principal {
            project: "proofs",
            actor,
            role,
        };
        self.writers
            .spawn(async move { edge::serve(&writer, &service, principal, actor).await });
        let connection = self.server.client().await;
        // A malformed probe gets a reply only after subscription and never reaches the decider.
        let subject = format!("trogonai.verification.v1.command.proofs.{actor}");
        tokio::time::timeout(Duration::from_secs(5), async {
            while connection.request(subject.clone(), bytes::Bytes::new()).await.is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        Ok(Grant {
            subject: actor,
            connection,
        })
    }
}

pub(super) fn requirement(task: &str, allocation: u64, ambiguous: bool) -> ProofRequirement {
    ProofRequirement {
        obligation: task.into(),
        task: task.into(),
        package: "package".into(),
        method: "tlc".into(),
        inventory: vec!["invariant".into()],
        controls: vec!["mutation".into()],
        slots: vec!["primary".into()],
        allocation,
        ambiguous,
    }
}

pub(super) fn command(id: &str, key: &str, version: u64, proof: Proof) -> Command {
    let action = Action::Proof(ProofCommand {
        revision: 1,
        action: Some(proof),
    });
    let kind = owner(&action).map_or("invalid", |(kind, _)| kind);
    Command {
        project: "proofs".into(),
        id: id.into(),
        kind: kind.into(),
        key: key.into(),
        expected_version: version,
        correlation: "rule".into(),
        cause: "recovery".into(),
        action: Some(action),
        pins: vec![],
    }
}

pub(super) fn take(id: &str, version: u64) -> Command {
    command(id, "task", version, Proof::TakeTask(TakeTask { duration: 10 }))
}

pub(super) fn submit(id: &str, version: u64, generation: u64, artifact: &ObjectPin) -> Command {
    let mut cmd = command(
        id,
        "task",
        version,
        Proof::SubmitWork(SubmitWork {
            generation,
            package: "package".into(),
            artifact: artifact.digest.clone(),
        }),
    );
    cmd.pins.push(artifact.clone());
    cmd
}

pub(super) fn check(id: &str, version: u64, round: u32, verifier: &str, deadline: u64) -> Command {
    command(
        id,
        "task",
        version,
        Proof::AuthorizeCheck(AuthorizeCheck {
            slot: "primary".into(),
            check: id.into(),
            verifier: verifier.into(),
            round,
            deadline,
        }),
    )
}

pub(super) fn events(receipts: &[Receipt]) -> Vec<&str> {
    receipts.iter().map(|receipt| receipt.event.as_str()).collect()
}
