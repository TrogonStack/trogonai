use super::*;

#[derive(Clone, Debug)]
enum Phase {
    Started,
    Applying(String),
    Probing,
    Routing(String),
    Serving,
    Drifted,
    Halting(String),
    Contained(String),
}

#[derive(Clone, Debug)]
pub(super) struct Deployment {
    start: StartDeployment,
    phase: Phase,
    activation: Option<RecordActivation>,
    probes: BTreeMap<String, RecordProbe>,
    uncertain: Option<String>,
}

impl Deployment {
    pub(super) fn baseline(&self) -> Option<&str> {
        match &self.phase {
            Phase::Serving => self.activation.as_ref().map(|a| a.deployment_ref.as_str()),
            Phase::Contained(baseline) => Some(baseline),
            _ => None,
        }
    }

    pub(super) fn contained(&self) -> bool {
        matches!(self.phase, Phase::Contained(_))
    }

    pub(super) fn serving(&self) -> Option<&str> {
        matches!(self.phase, Phase::Serving).then_some(self.start.release_id.as_str())
    }

    fn generation(&self, expected: u64) -> Result<(), String> {
        require(self.start.generation == expected, "stale target generation")
    }

    fn outstanding(&self, operation: &str) -> bool {
        match &self.phase {
            Phase::Applying(op) | Phase::Routing(op) | Phase::Halting(op) => op == operation,
            Phase::Probing => self.activation.as_ref().is_some_and(|a| {
                a.probe_slots
                    .iter()
                    .any(|slot| !self.probes.contains_key(slot) && probe_operation(&a.operation, slot) == operation)
            }),
            _ => false,
        }
    }

    fn activation(&self, expected: &str) -> Result<&RecordActivation, String> {
        self.activation
            .as_ref()
            .filter(|a| a.deployment_ref == expected)
            .ok_or_else(|| "wrong deployment receipt".to_owned())
    }

    fn probes_pass(&self, ctx: &Context<'_>, deployment: &str) -> Result<(), String> {
        let activation = self.activation(deployment)?;
        current(ctx, &[deployment, &activation.isolation_ref])?;
        require(
            activation.probe_slots.iter().all(|slot| {
                self.probes
                    .get(slot)
                    .is_some_and(|probe| probe.passed && !ctx.withdrawn.contains(&probe.evidence_ref))
            }),
            "missing or failed probe",
        )
    }

    fn check_probe(&self, p: &RecordProbe) -> Result<(), String> {
        self.generation(p.generation)?;
        let activation = self.activation(&p.deployment_ref)?;
        require(
            matches!(self.phase, Phase::Probing)
                && activation.probe_slots.contains(&p.slot)
                && p.operation == probe_operation(&activation.operation, &p.slot)
                && !self.probes.contains_key(&p.slot),
            "unexpected probe slot or operation",
        )
    }

    fn observe(&self, op: &str) -> Result<(), String> {
        require(
            self.uncertain.as_ref().is_none_or(|pending| pending == op),
            "another operation remains uncertain",
        )
    }
}

impl Lifecycle {
    fn current_release(
        &self,
        ctx: &Context<'_>,
        target: &str,
        start: &StartDeployment,
        published: &Published<'_>,
    ) -> Result<&Release, String> {
        let release = self.releases.get(&start.release_id).ok_or("unknown release")?;
        let (approval, reviewer) = release.approval.as_ref().ok_or("unapproved release")?;
        require(
            release.plan.target_id == target
                && start.plan_ref == release.plan.plan_ref
                && release.plan.baseline_generation.checked_add(1) == Some(start.generation)
                && start.baseline_ref == release.plan.baseline_ref
                && start.approval_ref == approval.approval_ref
                && start.artifact_ref == approval.artifact_ref,
            "deployment differs from approved plan",
        )?;
        self.check_approval(ctx, &start.release_id, release, approval, reviewer, published)?;
        Ok(release)
    }

    pub(super) fn check_deployment(
        &self,
        ctx: &Context<'_>,
        fact: &Fact,
        published: &Published<'_>,
    ) -> Result<(), String> {
        if let Fact::DeploymentStarted(p) = fact {
            let release = self.current_release(ctx, ctx.key, p, published)?;
            return self.baseline(&release.plan);
        }
        let target = self.deployments.get(ctx.key).ok_or("unknown deployment")?;
        match fact {
            Fact::DeploymentHalted(p) => {
                target.generation(p.generation)?;
                return require(
                    !matches!(target.phase, Phase::Halting(_) | Phase::Contained(_)),
                    "already halted",
                );
            }
            Fact::ContainmentConfirmed(p) => {
                target.generation(p.generation)?;
                return require(
                    matches!(&target.phase, Phase::Halting(op) if *op == p.operation),
                    "no matching halt",
                );
            }
            Fact::DeploymentDriftDetected(p) => {
                target.generation(p.generation)?;
                let expected = target
                    .baseline()
                    .or_else(|| target.activation.as_ref().map(|a| a.deployment_ref.as_str()))
                    .unwrap_or(&target.start.baseline_ref);
                return require(
                    !matches!(target.phase, Phase::Drifted | Phase::Halting(_))
                        && expected == p.expected_ref
                        && p.observed_ref != p.expected_ref,
                    "no attributable drift",
                );
            }
            Fact::DeploymentOutcomeUnknown(p) => {
                target.generation(p.generation)?;
                return require(
                    target.outstanding(&p.operation) && target.uncertain.is_none(),
                    "no pending operation",
                );
            }
            _ => {}
        }
        let release = self.current_release(ctx, ctx.key, &target.start, published)?;
        match fact {
            Fact::ApplyAuthorized(p) => {
                target.generation(p.generation)?;
                require(
                    matches!(target.phase, Phase::Started) && p.authority_ref == target.start.approval_ref,
                    "cannot install this generation",
                )
            }
            Fact::ActivationObserved(p) => {
                target.generation(p.generation)?;
                target.observe(&p.operation)?;
                require(
                    matches!(&target.phase, Phase::Applying(op) if *op == p.operation)
                        && p.artifact_ref == target.start.artifact_ref
                        && p.probe_slots == release.plan.probe_slots,
                    "incorrect operation, bytes or probe inventory",
                )?;
                current(ctx, &[&p.deployment_ref, &p.isolation_ref])
            }
            Fact::ProbeRecorded(p) => {
                target.observe(&p.operation)?;
                target.check_probe(p)
            }
            Fact::TrafficAuthorized(p) => {
                target.generation(p.generation)?;
                require(
                    matches!(target.phase, Phase::Probing)
                        && p.authority_ref == target.start.approval_ref
                        && target.uncertain.is_none(),
                    "cannot authorize traffic",
                )?;
                target.probes_pass(ctx, &p.deployment_ref)
            }
            Fact::DeploymentCompleted(p) => {
                target.generation(p.generation)?;
                target.observe(&p.operation)?;
                require(
                    matches!(&target.phase, Phase::Routing(op) if *op == p.operation),
                    "unconfirmed route",
                )?;
                current(ctx, &[&p.routing_ref, &p.health_ref])?;
                target.probes_pass(ctx, &p.deployment_ref)
            }
            _ => Err("unexpected deployment fact".into()),
        }
    }

    pub(super) fn fold_deployment(&mut self, ctx: &Context<'_>, fact: &Fact) -> Result<(), String> {
        if let Fact::DeploymentStarted(start) = fact {
            self.deployments.insert(
                ctx.key.to_owned(),
                Deployment {
                    start: start.clone(),
                    phase: Phase::Started,
                    activation: None,
                    probes: BTreeMap::new(),
                    uncertain: None,
                },
            );
            return Ok(());
        }
        let target = self.deployments.get_mut(ctx.key).ok_or("missing target generation")?;
        match fact {
            Fact::ApplyAuthorized(p) => target.phase = Phase::Applying(p.operation.clone()),
            Fact::ActivationObserved(p) => {
                target.activation = Some(p.clone());
                target.phase = Phase::Probing;
            }
            Fact::ProbeRecorded(p) => {
                target.probes.insert(p.slot.clone(), p.clone());
            }
            Fact::TrafficAuthorized(p) => target.phase = Phase::Routing(p.operation.clone()),
            Fact::DeploymentCompleted(_) => {
                self.deployed.insert(target.start.release_id.clone());
                target.phase = Phase::Serving;
            }
            Fact::DeploymentOutcomeUnknown(p) => {
                target.uncertain = Some(p.operation.clone());
                return Ok(());
            }
            Fact::DeploymentDriftDetected(_) => target.phase = Phase::Drifted,
            Fact::DeploymentHalted(p) => target.phase = Phase::Halting(p.operation.clone()),
            Fact::ContainmentConfirmed(p) => target.phase = Phase::Contained(p.baseline_ref.clone()),
            _ => return Err("unexpected deployment fact".into()),
        }
        target.uncertain = None;
        Ok(())
    }

    pub(super) fn rollout_pending(&self, ctx: &Context<'_>, operation: &str, published: &Published<'_>) -> bool {
        self.deployments.iter().any(|(key, target)| {
            if target.uncertain.is_some() || !target.outstanding(operation) {
                return false;
            }
            if matches!(target.phase, Phase::Halting(_)) {
                return true;
            }
            if self.current_release(ctx, key, &target.start, published).is_err() {
                return false;
            }
            if let Some(activation) = &target.activation {
                if current(ctx, &[&activation.deployment_ref, &activation.isolation_ref]).is_err() {
                    return false;
                }
                if matches!(target.phase, Phase::Routing(_)) {
                    return target.probes_pass(ctx, &activation.deployment_ref).is_ok();
                }
            }
            true
        })
    }
}

impl Deployment {
    pub(super) fn generation_number(&self) -> u64 {
        self.start.generation
    }

    pub(super) fn phase(&self) -> &'static str {
        if self.uncertain.is_some() {
            return "uncertain";
        }
        match &self.phase {
            Phase::Started => "started",
            Phase::Applying(_) => "applying",
            Phase::Probing if self.probes.values().any(|probe| !probe.passed) => "probe_failed",
            Phase::Probing => "probing",
            Phase::Routing(_) => "routing",
            Phase::Serving => "serving",
            Phase::Drifted => "drifted",
            Phase::Halting(_) => "halting",
            Phase::Contained(_) => "contained",
        }
    }
}
