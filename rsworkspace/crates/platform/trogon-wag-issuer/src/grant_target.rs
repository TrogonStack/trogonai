use std::collections::BTreeMap;

use crate::{AgentSubject, IssuerUrl};

/// A resource an administrator has let an agent reach, with the
/// authorization server that protects it pinned when the target was set up.
/// The agent names a target, never an audience: a grant's `aud` is always a
/// pinned authorization server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantTarget {
    resource: String,
    authorization_server: IssuerUrl,
    scope: Vec<String>,
}

impl GrantTarget {
    /// `scope` is what the grant asserts; empty leaves it to the receiver.
    pub fn new(resource: impl Into<String>, authorization_server: IssuerUrl, scope: Vec<String>) -> Self {
        Self {
            resource: resource.into(),
            authorization_server,
            scope,
        }
    }

    pub fn resource(&self) -> &str {
        &self.resource
    }

    pub fn authorization_server(&self) -> &IssuerUrl {
        &self.authorization_server
    }

    pub fn scope(&self) -> &[String] {
        &self.scope
    }
}

/// Which targets each agent may get grants for.
pub trait GrantPolicy: Send + Sync {
    /// The target for `resource`, if `agent` may get grants for it.
    fn target(&self, agent: &AgentSubject, resource: &str) -> Option<GrantTarget>;
}

/// A fixed policy, for tests and single-tenant deployments.
#[derive(Default)]
pub struct StaticGrantPolicy {
    targets: BTreeMap<AgentSubject, Vec<GrantTarget>>,
}

impl StaticGrantPolicy {
    pub fn allow(&mut self, agent: AgentSubject, target: GrantTarget) {
        self.targets.entry(agent).or_default().push(target);
    }
}

impl GrantPolicy for StaticGrantPolicy {
    fn target(&self, agent: &AgentSubject, resource: &str) -> Option<GrantTarget> {
        self.targets
            .get(agent)?
            .iter()
            .find(|target| target.resource == resource)
            .cloned()
    }
}
