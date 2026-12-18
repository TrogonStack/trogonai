use super::constants::{BOARD, BUILD, HALT, INSTALL, ROUTE};
use super::*;
use crate::wire::{fact::Value, lifecycle_event::Fact as Event};
use crate::{lifecycle::probe_operation, target, target_worker};

fn probes() -> Vec<String> {
    vec!["resume".into(), "reject".into()]
}

impl Run<'_> {
    /// Import an observed provider result against the recorded delivery digest.
    async fn import(&self, label: &str, operation: &str, observed: &str) -> Result<()> {
        let state = self.service.load(self.project).await?;
        let delivery = state.deliveries.get(operation).context("missing provider request")?;
        self.send(
            &format!("begin-{label}"),
            operation,
            "adapter",
            Action::BeginDelivery(BeginDelivery {
                source: delivery.source.clone(),
                digest: delivery.digest.clone(),
                worker: self.actor("adapter"),
                cutoff: self.deadline,
            }),
            vec![],
        )
        .await?;
        self.send(
            &format!("settle-{label}"),
            operation,
            "reader",
            Action::SettleDelivery(SettleDelivery {
                attempt: 1,
                provider_ref: observed.into(),
                digest: delivery.digest.clone(),
                disposition: "accepted".into(),
            }),
            vec![],
        )
        .await
    }

    fn accepted_at(&self) -> Result<u64> {
        if let Some(previous) = self.prior.get("wf-patch")
            && let Some(Outcome::Accepted(fact)) = &previous.outcome
            && let Some(Value::Lifecycle(event)) = &fact.value
            && let Some(Event::PatchSubmitted(submission)) = &event.fact
        {
            return Ok(submission.accepted_at);
        }
        now()
    }

    pub(super) async fn request_implementation(&self) -> Result<()> {
        let p = &self.inputs.products;
        self.send(
            "request",
            CHANGE,
            "engineering",
            lifecycle(Change::RequestImplementation(RequestImplementation {
                request_key: BOARD.into(),
                base_ref: p.base_ref.clone(),
                contract_ref: p.design_ref.clone(),
                destination: "board".into(),
                max_attempts: 1,
                deadline: self.deadline,
            })),
            vec![],
        )
        .await
    }

    pub(super) async fn import_submission(&self, p: &input::Submission) -> Result<()> {
        let scope = &self.inputs.products;
        self.import("board", BOARD, &p.link_ref).await?;
        self.send(
            "link",
            CHANGE,
            "board",
            lifecycle(Change::LinkIssue(LinkIssue {
                request_key: BOARD.into(),
                issue_ref: p.issue_ref.clone(),
                link_ref: p.link_ref.clone(),
            })),
            vec![self.pin(&serde_json::to_vec(p)?).await?],
        )
        .await?;
        self.send(
            "launch",
            CHANGE,
            "board",
            lifecycle(Change::StartPatchAttempt(StartPatchAttempt {
                issue_ref: p.issue_ref.clone(),
                board_task_id: p.board_task_id.clone(),
                epoch: p.epoch,
                principal_id: p.principal_id.clone(),
                claim_ref: p.claim_ref.clone(),
                base_ref: scope.base_ref.clone(),
                profile_ref: scope.profile_ref.clone(),
                launch_key: p.launch_key.clone(),
                expires_at: self.deadline,
            })),
            vec![],
        )
        .await?;
        self.import("harness", &p.launch_key, &p.completion_ref).await?;
        self.send(
            "patch",
            CHANGE,
            "board",
            lifecycle(Change::SubmitPatch(SubmitPatch {
                board_task_id: p.board_task_id.clone(),
                epoch: p.epoch,
                principal_id: p.principal_id.clone(),
                launch_key: p.launch_key.clone(),
                completion_ref: p.completion_ref.clone(),
                patch_ref: p.patch_ref.clone(),
                run_ref: p.run_ref.clone(),
                controls_ref: p.controls_ref.clone(),
                source_ref: self.inputs.subject().into(),
                accepted_at: self.accepted_at()?,
            })),
            vec![],
        )
        .await
    }

    pub(super) async fn release(&self) -> Result<Progress> {
        let inputs = &self.inputs;
        let p = &inputs.products;
        let candidate = if self.options.rehearsal {
            self.reference("candidate")
        } else {
            inputs.subject().into()
        };
        let plan = self.reference("plan");
        let suite = target::suite_digest();
        let checks = vec!["scheduler-conformance".into(), "resume-after-removal".into()];
        self.send(
            "candidate",
            CHANGE,
            "gate",
            lifecycle(Change::ConfirmCandidate(ConfirmCandidate {
                candidate_ref: candidate.clone(),
                design_ref: p.design_ref.clone(),
                source_ref: inputs.subject().into(),
                packet_ref: inputs.policy.clone(),
            })),
            vec![],
        )
        .await?;
        self.send(
            "build",
            RELEASE,
            "operator",
            lifecycle(Change::RequestBuild(RequestBuild {
                plan: Some(ReleasePlan {
                    change_id: CHANGE.into(),
                    candidate_ref: candidate.clone(),
                    source_ref: inputs.subject().into(),
                    plan_ref: plan.clone(),
                    target_id: TARGET.into(),
                    baseline_generation: 0,
                    baseline_ref: "empty".into(),
                    builder_id: self.actor("builder"),
                    check_items: checks.clone(),
                    probe_slots: probes(),
                    deadline: self.deadline,
                }),
                build_key: BUILD.into(),
            })),
            vec![],
        )
        .await?;
        let signed;
        let built = if let Some(rehearsal) = &inputs.rehearsal {
            rehearsal
        } else {
            let request = build::Request::new(self, plan.clone())?;
            let dir = self.options.release_dir.as_ref().context("missing release directory")?;
            if !self.done("build") || !dir.join("build/provenance.json").try_exists()? {
                ensure!(!self.done("begin-builder"), "signed provenance disappeared");
                let mut stop = self
                    .progress(
                        "build",
                        "Send the approved request to the independent builder. Resume with its signed component."
                            .into(),
                    )
                    .await?;
                stop.build = Some(request);
                return Ok(stop);
            }
            let opts = self.options.clone();
            signed = tokio::task::spawn_blocking(move || build::Artifact::verify(&opts, &request)).await??;
            &signed
        };
        let provenance = self.pin(&built.provenance).await?;
        let artifact = self.pin(&built.component).await?;
        self.import("builder", BUILD, &provenance.digest).await?;
        self.send(
            "record-build",
            RELEASE,
            "builder",
            lifecycle(Change::RecordBuild(RecordBuild {
                build_key: BUILD.into(),
                source_ref: inputs.subject().into(),
                artifact_ref: artifact.digest.clone(),
                provenance_ref: provenance.digest.clone(),
            })),
            vec![artifact, provenance],
        )
        .await?;
        if !self.done("check-component") {
            let bytes = built.component.clone();
            tokio::task::spawn_blocking(move || target::qualify(&bytes)).await??;
        }
        let report = self
            .pin(&serde_json::to_vec(&(
                "scheduler-conformance-v1",
                &built.artifact,
                &suite,
                &checks,
                "passed",
            ))?)
            .await?;
        self.send(
            "check-component",
            RELEASE,
            "checker",
            lifecycle(Change::RecordArtifactChecks(RecordArtifactChecks {
                artifact_ref: built.artifact.clone(),
                checked_items: checks,
                results_ref: report.digest.clone(),
                compatibility_ref: suite,
                checker_ref: report.digest.clone(),
                passed: true,
            })),
            vec![report.clone()],
        )
        .await?;
        if let Some(stop) = self
            .review(
                "release-review",
                "approve-release",
                RELEASE,
                lifecycle(Change::ApproveRelease(ApproveRelease {
                    candidate_ref: candidate,
                    plan_ref: plan,
                    artifact_ref: built.artifact.clone(),
                    packet_ref: report.digest,
                    approval_ref: self.reference("release-review"),
                    expires_at: self.deadline,
                    grant_refs: vec![],
                })),
                vec![],
            )
            .await?
        {
            return Ok(stop);
        }
        self.deploy(built).await
    }

    async fn deliver(&self, operation: &str, component: Option<&std::path::Path>) -> Result<TargetReceipt> {
        target_worker::deliver(self.store, self.project, &self.options.root, operation, component).await
    }

    async fn observe(&self, label: &str, action: Change, receipt: &TargetReceipt) -> Result<()> {
        self.send(
            label,
            TARGET,
            "observer",
            lifecycle(action),
            vec![self.pin(&receipt.encode_to_vec()).await?],
        )
        .await
    }

    async fn deploy(&self, built: &build::Artifact) -> Result<Progress> {
        let approval = self.reference("release-review");
        let component = &built.artifact;
        self.send(
            "deploy",
            TARGET,
            "controller",
            lifecycle(Change::StartDeployment(StartDeployment {
                release_id: RELEASE.into(),
                generation: 1,
                approval_ref: approval.clone(),
                plan_ref: self.reference("plan"),
                artifact_ref: component.clone(),
                baseline_ref: "empty".into(),
            })),
            vec![],
        )
        .await?;
        self.send(
            "install",
            TARGET,
            "controller",
            lifecycle(Change::AuthorizeApply(AuthorizeApply {
                generation: 1,
                authority_ref: approval.clone(),
                operation: INSTALL.into(),
            })),
            vec![],
        )
        .await?;
        let installed = self.deliver(INSTALL, Some(&built.path)).await?;
        ensure!(
            installed.artifact_ref == *component && installed.suite_digest == target::suite_digest(),
            "wrong activation"
        );
        let deployment = &installed.deployment_ref;
        self.observe(
            "activation",
            Change::RecordActivation(RecordActivation {
                generation: 1,
                operation: INSTALL.into(),
                artifact_ref: component.clone(),
                deployment_ref: deployment.clone(),
                isolation_ref: installed.evidence_ref.clone(),
                probe_slots: probes(),
            }),
            &installed,
        )
        .await?;
        for slot in probes() {
            let operation = probe_operation(INSTALL, &slot);
            let probe = self.deliver(&operation, None).await?;
            self.observe(
                &format!("probe-{slot}"),
                Change::RecordProbe(RecordProbe {
                    generation: 1,
                    deployment_ref: deployment.clone(),
                    slot,
                    operation,
                    evidence_ref: probe.evidence_ref.clone(),
                    passed: probe.passed,
                }),
                &probe,
            )
            .await?;
            ensure!(probe.passed, "failed Scheduler probe, route remains closed");
        }
        self.send(
            "traffic",
            TARGET,
            "controller",
            lifecycle(Change::AuthorizeTraffic(AuthorizeTraffic {
                generation: 1,
                deployment_ref: deployment.clone(),
                authority_ref: approval,
                operation: ROUTE.into(),
            })),
            vec![],
        )
        .await?;
        let routed = self.deliver(ROUTE, None).await?;
        let target = target::LocalTarget::open(&self.options.root, TARGET)?;
        if !self.done("halt") {
            ensure!(
                target.readback()?.as_ref() == Some(&routed) && target.routed_bytes()? == built.component,
                "route does not select the reviewed Scheduler bytes"
            );
        }
        self.observe(
            "complete",
            Change::CompleteDeployment(CompleteDeployment {
                generation: 1,
                deployment_ref: deployment.clone(),
                operation: ROUTE.into(),
                routing_ref: routed.evidence_ref.clone(),
                health_ref: component.clone(),
            }),
            &routed,
        )
        .await?;
        if self.options.incident || self.done("finding") {
            return self.incident(&target, &routed).await;
        }
        let state = self.service.load(self.project).await?;
        if !state.published("design-proof", &self.inputs.products.design_ref)
            || !state.published("source-proof", self.inputs.subject())
            || state.withdrawn.contains(component)
        {
            return self
                .progress(
                    "held",
                    "Inspect the changed release authority before using the local route".into(),
                )
                .await;
        }
        self.progress(
            "complete",
            "Inspect the local Scheduler route and retained receipts".into(),
        )
        .await
    }

    async fn incident(&self, target: &target::LocalTarget, route: &TargetReceipt) -> Result<Progress> {
        ensure!(self.options.rehearsal, "injected findings are rehearsal-only");
        let observation = self
            .pin(&serde_json::to_vec(&(
                "rehearsal-only",
                "unexpected-resume",
                &route.evidence_ref,
            ))?)
            .await?;
        self.send(
            "finding",
            "scheduler-incident",
            "detector",
            lifecycle(Change::RecordFinding(RecordFinding {
                source_key: "rehearsal-unexpected-resume".into(),
                rule: "rehearsal-only-resume-after-removal".into(),
                observation_ref: observation.digest.clone(),
                assessment_ref: "rehearsal-injection".into(),
                target_id: TARGET.into(),
                claim_id: "source-proof".into(),
                credible: true,
            })),
            vec![observation.clone()],
        )
        .await?;
        self.send(
            "halt",
            TARGET,
            "incident",
            lifecycle(Change::HaltDeployment(HaltDeployment {
                generation: 1,
                operation: HALT.into(),
                reason: "Injected rehearsal finding".into(),
                cause_ref: observation.digest,
            })),
            vec![],
        )
        .await?;
        let halted = self.deliver(HALT, None).await?;
        ensure!(
            target.readback()?.as_ref() == Some(&halted) && target.routed_bytes().is_err(),
            "target still routed"
        );
        self.observe(
            "contain",
            Change::ConfirmContainment(ConfirmContainment {
                generation: 1,
                operation: HALT.into(),
                settlements_ref: halted.evidence_ref.clone(),
                fence_ref: halted.evidence_ref.clone(),
                baseline_ref: halted.evidence_ref.clone(),
            }),
            &halted,
        )
        .await?;
        self.progress(
            "incident",
            "Inspect the held source guarantee and contained local target".into(),
        )
        .await
    }
}
