//! Synthetic identities and provider observations. JetStream and Object Store are real.
#[path = "support/lifecycle.rs"]
mod support;

use anyhow::{Context as _, Result, ensure};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_verification::{
    Journal, Principal, Project, Service,
    jetstream::JetStreamJournal,
    owner,
    wire::{command::Action as A, lifecycle_command::Action as L, proof_command::Action as P, *},
};

const DEMO: &str = "scheduler";
const POLICY: &str = "policy-v1";

struct Journey {
    store: JetStreamJournal,
    service: Service<JetStreamJournal>,
}

impl Journey {
    async fn request(&self, key: &str, action: A, pins: Vec<ObjectPin>) -> Result<Command> {
        let state = self.service.load(DEMO).await?;
        let (kind, _) = owner(&action)?;
        Ok(Command {
            project: DEMO.into(),
            id: format!("intent-{}", state.position + 1),
            key: key.into(),
            kind: kind.into(),
            expected_version: state.version(kind, key),
            correlation: "scheduler-release".into(),
            cause: "integration-test".into(),
            pins,
            action: Some(action),
        })
    }

    async fn send(&self, actor: &str, cmd: &Command) -> Result<Receipt> {
        let (_, role) = owner(cmd.action.as_ref().context("action")?)?;
        self.service
            .submit(
                Principal {
                    project: DEMO,
                    actor,
                    role,
                },
                cmd,
            )
            .await
    }

    async fn accept(&self, actor: &str, key: &str, action: A, pins: Vec<ObjectPin>) -> Result<Receipt> {
        let cmd = self.request(key, action, pins).await?;
        let receipt = self.send(actor, &cmd).await?;
        ensure!(
            receipt.refusal.is_empty(),
            "{key}: {actor}: {:?}: {}",
            cmd.action,
            receipt.refusal
        );
        Ok(receipt)
    }

    async fn proof(&self, actor: &str, key: &str, action: P, pins: Vec<ObjectPin>) -> Result<()> {
        self.accept(
            actor,
            key,
            A::Proof(ProofCommand {
                revision: 1,
                action: Some(action),
            }),
            pins,
        )
        .await?;
        Ok(())
    }

    async fn scan(&self, expected: &[&str]) -> Result<()> {
        let receipts = self.service.process(DEMO, 12).await?;
        assert_eq!(receipts.iter().map(|r| r.event.as_str()).collect::<Vec<_>>(), expected);
        Ok(())
    }

    async fn verify(&self, claim: &str, manifest: &str, method: &str) -> Result<String> {
        let task = format!("work-{claim}");
        let check = format!("check-{claim}");
        let package = format!("package-{claim}");
        let inventory = vec!["terminal-removal".to_owned()];
        let controls = vec!["mutant".to_owned()];
        let requirement = ProofRequirement {
            obligation: "removal".into(),
            task: task.clone(),
            package: package.clone(),
            method: method.into(),
            inventory: inventory.clone(),
            controls: controls.clone(),
            slots: vec!["primary".into()],
            allocation: 40,
            ambiguous: false,
        };
        self.proof(
            "author",
            claim,
            P::ProposeClaim(ProposeClaim {
                manifest: manifest.into(),
                objective: "no resume after removal".into(),
                domain: "one schedule".into(),
                requirements: vec![requirement],
            }),
            vec![],
        )
        .await?;
        self.proof(
            "reviewer",
            claim,
            P::AdmitClaim(AdmitClaim {
                manifest: manifest.into(),
                policy: POLICY.into(),
                allowance: 60,
                attempts: 2,
                rounds: 2,
                deadline: 900,
                rationale: "bounded experiment".into(),
            }),
            vec![],
        )
        .await?;
        self.scan(&["WorkAuthorized", "TaskOffered"]).await?;
        self.proof("contributor", &task, P::TakeTask(TakeTask { duration: 60 }), vec![])
            .await?;
        let artifact: ObjectPin = self.store.stage(DEMO, package.as_bytes()).await?.into();
        self.proof(
            "contributor",
            &task,
            P::SubmitWork(SubmitWork {
                generation: 1,
                package,
                artifact: artifact.digest.clone(),
            }),
            vec![artifact.clone()],
        )
        .await?;
        self.proof(
            "coordinator",
            &task,
            P::AuthorizeCheck(AuthorizeCheck {
                slot: "primary".into(),
                check: check.clone(),
                round: 1,
                verifier: "checker".into(),
                deadline: 200,
            }),
            vec![],
        )
        .await?;
        self.scan(&["CheckRequested"]).await?;
        let result: ObjectPin = self
            .store
            .stage(DEMO, format!("test-only-{claim}").as_bytes())
            .await?
            .into();
        self.proof(
            "checker",
            &check,
            P::RecordSupport(RecordSupport {
                receipt: result.digest.clone(),
                artifact: artifact.digest,
                manifest: manifest.into(),
                method: method.into(),
                inventory,
                controls,
            }),
            vec![result.clone()],
        )
        .await?;
        self.scan(&["TaskConcluded"]).await?;
        let decision = format!("decision-{claim}");
        self.proof(
            "reviewer",
            claim,
            P::AcceptClaim(AcceptClaim {
                decision: decision.clone(),
                route: String::new(),
                receipts: vec![result.digest.clone()],
            }),
            vec![],
        )
        .await?;
        self.proof(
            "reviewer",
            claim,
            P::PublishGuarantee(PublishGuarantee {
                decision,
                publication: format!("publication-{claim}"),
                approval: format!("approval-{claim}"),
            }),
            vec![],
        )
        .await?;
        assert!(self.service.load(DEMO).await?.published(claim, manifest));
        Ok(result.digest)
    }

    async fn deliver(&self, operation: &str) -> Result<()> {
        let state = self.service.load(DEMO).await?;
        let work = state.deliveries.get(operation).context("operation")?;
        let action = A::BeginDelivery(BeginDelivery {
            source: work.source.clone(),
            digest: work.digest.clone(),
            worker: "dispatcher".into(),
            cutoff: 180,
        });
        let start = self.request(operation, action, vec![]).await?;
        let receipt = self.send("dispatcher", &start).await?;
        ensure!(receipt.event == "DeliveryStarted", "{operation}: {}", receipt.refusal);
        assert_eq!(receipt, self.send("dispatcher", &start).await?);
        if operation == "brief" {
            self.accept(
                "reader",
                operation,
                A::FlagDeliveryUncertainty(FlagDeliveryUncertainty {
                    attempt: 1,
                    reason: "lost reply".into(),
                }),
                vec![],
            )
            .await?;
            let repeat = self.request(operation, start.action.context("begin")?, vec![]).await?;
            assert!(!self.send("dispatcher", &repeat).await?.refusal.is_empty());
        }
        self.accept(
            "reader",
            operation,
            A::SettleDelivery(SettleDelivery {
                attempt: 1,
                provider_ref: format!("accepted-{operation}"),
                disposition: "accepted".into(),
                digest: work.digest.clone(),
            }),
            vec![],
        )
        .await?;
        Ok(())
    }

    async fn release(&self, withdraw: bool) -> Result<()> {
        self.accept(
            "owner",
            "scope",
            A::RegisterProject(RegisterProject {
                name: "scheduler".into(),
                source_scope: "scheduler".into(),
                policy: POLICY.into(),
            }),
            vec![],
        )
        .await?;
        let mut receipt = String::new();
        let mut approval = None;
        #[cfg(feature = "scheduler-target")]
        let target = local::Target::new()?;
        for (key, actor, action) in support::lifecycle_steps() {
            #[cfg(feature = "scheduler-target")]
            let action = target.bind(action)?;
            if matches!(action, L::ApproveDesign(_)) {
                self.verify("design-proof", "design-v1", "tlc").await?;
            }
            if matches!(action, L::ConfirmCandidate(_)) {
                receipt = self.verify("source-proof", "source-v1", "lean").await?;
            }
            let command = self
                .request(
                    key,
                    A::Lifecycle(LifecycleCommand {
                        action: Some(action.clone()),
                    }),
                    vec![],
                )
                .await?;
            if withdraw && matches!(action, L::StartDeployment(_)) {
                self.accept(
                    "owner",
                    "scope",
                    A::WithdrawEvidence(WithdrawEvidence {
                        target: receipt,
                        reason: "untrusted receipt".into(),
                    }),
                    vec![],
                )
                .await?;
                let (issuer, original, prior) = approval.context("approval")?;
                assert_eq!(prior, self.send(issuer, &original).await?);
                let mut fresh = command;
                fresh.id = "rollout".into();
                let denial = self.send(actor, &fresh).await?;
                assert!(!denial.refusal.is_empty());
                assert_eq!(denial, self.send(actor, &fresh).await?);
                let state = self.service.load(DEMO).await?;
                assert_eq!(state.version("deployment", "scheduler"), 0);
                assert!(!state.published("source-proof", "source-v1"));
                return Ok(());
            }
            let committed = self.send(actor, &command).await?;
            ensure!(committed.refusal.is_empty(), "{action:?}: {}", committed.refusal);
            if matches!(action, L::ApproveRelease(_)) {
                approval = Some((actor, command, committed.clone()));
            }
            let state = self.service.load(DEMO).await?;
            for delivery in state.deliveries.values().filter(|d| d.source == committed.id) {
                #[cfg(feature = "scheduler-target")]
                if matches!(delivery.work.destination.as_str(), "runtime" | "probe") {
                    target.send(&self.store, &delivery.work.operation).await?;
                    continue;
                }
                self.deliver(&delivery.work.operation).await?;
            }
        }
        ensure!(!withdraw, "withdrawal path not reached");
        #[cfg(feature = "scheduler-target")]
        target.verify_route()?;
        let prefix = self.store.read(DEMO).await?;
        let reconstructed = Project::replay(DEMO, &prefix)?;
        assert_eq!(
            reconstructed.receipts.last().context("last receipt")?.event,
            "DeploymentCompleted"
        );
        assert!(reconstructed.deliveries.values().all(|d| d.accepted()));
        self.scan(&[]).await?;
        assert_eq!(self.store.read(DEMO).await?, prefix);
        self.accept(
            "detector",
            "incident",
            A::Lifecycle(LifecycleCommand {
                action: Some(L::RecordFinding(RecordFinding {
                    source_key: "unexpected-resume".into(),
                    rule: "resume".into(),
                    observation_ref: "observed".into(),
                    assessment_ref: "credible".into(),
                    target_id: "scheduler".into(),
                    claim_id: "source-proof".into(),
                    credible: true,
                })),
            }),
            vec![],
        )
        .await?;
        assert!(!self.service.load(DEMO).await?.published("source-proof", "source-v1"));
        Ok(())
    }
}

async fn exercise(withdraw: bool) -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let store = JetStreamJournal::open(server.client().await, 1).await?;
    let service = Service::with_clock(store.clone(), || Ok(100));
    Journey { store, service }.release(withdraw).await
}

#[tokio::test]
async fn reviewed_change_survives_replay_and_runtime_feedback_holds_the_proof() -> Result<()> {
    exercise(false).await
}

#[tokio::test]
async fn original_approval_survives_withdrawal_without_granting_deployment() -> Result<()> {
    exercise(true).await
}

#[cfg(feature = "scheduler-target")]
#[path = "support/local.rs"]
mod local;
