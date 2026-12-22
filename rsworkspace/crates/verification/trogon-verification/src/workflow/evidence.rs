use super::*;

impl Run<'_> {
    async fn scan(&self) -> Result<()> {
        for receipt in self.service.process(self.project, 8).await? {
            ensure!(
                receipt.refusal.is_empty(),
                "proof processor refused: {}",
                receipt.refusal
            );
        }
        Ok(())
    }

    pub(super) async fn verify(&self, phase: &str, subject: &str, evidence: &Evidence) -> Result<Option<Progress>> {
        let design = phase == "design";
        let (method, objective, domain) = if design {
            (
                "tlc",
                "The reviewed Scheduler wakeup protocol passes its guarded model and control inventory",
                "Bounded Scheduler journal models and storage tests, excluding cluster failover",
            )
        } else {
            (
                "lean",
                "The Scheduler owner proof inventory includes removalPreventsResume",
                "Recorded Rust replay, resume and encoding paths under the owner receipt assumptions",
            )
        };
        let claim = format!("{phase}-proof");
        let task = format!("{phase}-task");
        let check = format!("{phase}-check");
        let producer = &evidence.checked;
        let observations = &producer.observation;
        let slot = "independent-inspection";
        let requirement = ProofRequirement {
            obligation: producer.producer.clone(),
            task: task.clone(),
            package: producer.receipt.clone(),
            method: method.into(),
            inventory: observations.inventory.clone(),
            controls: observations.controls.clone(),
            slots: vec![slot.into()],
            allocation: 1,
            ambiguous: false,
        };
        self.send(
            &format!("{phase}-propose"),
            &claim,
            "author",
            proof(Proof::ProposeClaim(ProposeClaim {
                manifest: subject.into(),
                objective: objective.into(),
                domain: domain.into(),
                requirements: vec![requirement],
            })),
            vec![],
        )
        .await?;
        let admission = format!("{phase}-admission");
        if let Some(stop) = self
            .review(
                &admission,
                &admission,
                &claim,
                proof(Proof::AdmitClaim(AdmitClaim {
                    manifest: subject.into(),
                    policy: self.inputs.policy.clone(),
                    allowance: 1,
                    attempts: 1,
                    rounds: 1,
                    deadline: self.deadline,
                    rationale: "One bounded inspection of the pinned Scheduler evidence and negative controls".into(),
                })),
                vec![],
            )
            .await?
        {
            return Ok(Some(stop));
        }
        let lease = format!("{phase}-lease");
        if !self.done(&lease) {
            ensure!(now()?.saturating_add(300) < self.deadline, "admission window elapsed");
            self.scan().await?;
        }
        self.send(
            &lease,
            &task,
            "contributor",
            proof(Proof::TakeTask(TakeTask { duration: 300 })),
            vec![],
        )
        .await?;
        let mut objects = Vec::new();
        for bytes in &evidence.objects {
            objects.push(self.pin(bytes).await?);
        }
        self.send(
            &format!("{phase}-submit"),
            &task,
            "contributor",
            proof(Proof::SubmitWork(SubmitWork {
                generation: 1,
                package: producer.receipt.clone(),
                artifact: producer.receipt.clone(),
            })),
            objects,
        )
        .await?;
        let receipt = self.pin(&evidence.report).await?;
        self.send(
            &format!("{phase}-authorize"),
            &task,
            "coordinator",
            proof(Proof::AuthorizeCheck(AuthorizeCheck {
                slot: slot.into(),
                check: check.clone(),
                round: 1,
                verifier: self.actor("verifier"),
                deadline: self.deadline,
            })),
            vec![receipt.clone()],
        )
        .await?;
        if !self.done(&check) {
            self.scan().await?;
            let dir = self.options.evidence.clone();
            let key = producer.receipt.clone();
            let name = producer.producer.clone();
            let inspected = if !design && !self.options.rehearsal {
                let opts = self.options.clone();
                let project = self.project.to_owned();
                let reviewer = self.reviewer.to_owned();
                tokio::task::spawn_blocking(move || Inputs::load(&opts, &project, &reviewer))
                    .await??
                    .source
                    .context("missing reviewed proof")?
            } else {
                tokio::task::spawn_blocking(move || Evidence::inspect(&dir, &key, &name)).await??
            };
            ensure!(inspected.report == evidence.report, "evidence changed after submission");
        }
        let result = proof(Proof::RecordSupport(RecordSupport {
            receipt: receipt.digest.clone(),
            artifact: producer.receipt.clone(),
            manifest: subject.into(),
            method: method.into(),
            inventory: observations.inventory.clone(),
            controls: observations.controls.clone(),
        }));
        if let Some(stop) = self
            .review(&check, &check, &check, result, vec![receipt.clone()])
            .await?
        {
            return Ok(Some(stop));
        }
        let acceptance = format!("{phase}-accept");
        if !self.done(&acceptance) {
            self.scan().await?;
        }
        let review = format!("{phase}-review");
        let decision = self.reference(&acceptance);
        let accept = proof(Proof::AcceptClaim(AcceptClaim {
            decision: decision.clone(),
            route: String::new(),
            receipts: vec![receipt.digest],
        }));
        if let Some(stop) = self.review(&review, &acceptance, &claim, accept, vec![]).await? {
            return Ok(Some(stop));
        }
        let publication = format!("{phase}-publish");
        self.review(
            &review,
            &publication,
            &claim,
            proof(Proof::PublishGuarantee(PublishGuarantee {
                decision,
                publication: self.reference(&publication),
                approval: self.reference(&review),
            })),
            vec![],
        )
        .await
    }
}
