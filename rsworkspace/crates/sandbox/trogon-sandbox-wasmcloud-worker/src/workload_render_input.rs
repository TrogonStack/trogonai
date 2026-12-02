use std::collections::BTreeMap;
use std::num::NonZeroU32;

use crate::WorkloadName;
use crate::constants::{ATTEMPT_ANNOTATION, LEASE_ANNOTATION, TOKEN_ENV, WORKER_ANNOTATION};

/// Everything needed to render one attempt's workload, whichever host runs it. Each backend renders
/// its own document from this at its own boundary, so the lease inputs have one definition.
#[derive(Debug, Clone)]
pub struct WorkloadRenderInput<'a> {
    pub namespace: &'a str,
    /// The worker placing the workload. It is written on the workload so reconciliation leaves the
    /// workloads of other workers in the namespace alone.
    pub worker_id: &'a str,
    pub lease_id: &'a str,
    /// The dispatch attempt, which with the lease makes the workload name.
    pub attempt: &'a str,
    /// Digest-pinned image reference from the publisher.
    pub image: &'a str,
    pub env: &'a BTreeMap<String, String>,
    pub run_token: &'a str,
    /// Ingress domain, for example `localhost`. The host is `<name>.<ingress_domain>`.
    pub ingress_domain: &'a str,
    /// Adds the unsigned annotation. Required while images are not signed.
    pub allow_unsigned: bool,
    /// The memory budget. A host that enforces it is told; the guest's memories are capped either
    /// way.
    pub memory_mib: NonZeroU32,
    /// Hosts the guest may reach. Empty denies all egress.
    pub allowed_hosts: &'a [String],
}

impl WorkloadRenderInput<'_> {
    /// The workload name, which is also the ingress host label.
    pub fn name(&self) -> WorkloadName {
        WorkloadName::for_attempt(self.lease_id, self.attempt)
    }

    /// The host the workload answers on.
    pub fn ingress_host(&self) -> String {
        format!("{}.{}", self.name(), self.ingress_domain)
    }

    /// The annotations that tell which worker, lease and attempt a workload belongs to.
    pub fn ownership_annotations(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            (WORKER_ANNOTATION.to_string(), self.worker_id.to_string()),
            (LEASE_ANNOTATION.to_string(), self.lease_id.to_string()),
            (ATTEMPT_ANNOTATION.to_string(), self.attempt.to_string()),
        ])
    }

    /// The guest's environment: the spec's, plus the run token, which wins over a spec value of the
    /// same name.
    pub fn environment(&self) -> BTreeMap<String, String> {
        let mut environment = self.env.clone();
        environment.insert(TOKEN_ENV.to_string(), self.run_token.to_string());
        environment
    }
}
