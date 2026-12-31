use trogon_identity_types::SubjectPrincipal;

#[derive(Debug, Clone)]
pub struct OnePrincipalServerSubject {
    prefix: crate::McpPrefix,
    server_id: crate::McpPeerId,
    caller: SubjectPrincipal,
}

impl OnePrincipalServerSubject {
    pub fn new(prefix: &crate::McpPrefix, server_id: &crate::McpPeerId, caller: &SubjectPrincipal) -> Self {
        Self {
            prefix: prefix.clone(),
            server_id: server_id.clone(),
            caller: caller.clone(),
        }
    }
}

impl std::fmt::Display for OnePrincipalServerSubject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}.v1.server.{}.{}.>",
            self.prefix.as_str(),
            self.server_id.as_str(),
            self.caller
        )
    }
}

impl super::super::markers::Subscribable for OnePrincipalServerSubject {}
