use trogon_identity_types::SubjectPrincipal;

#[derive(Debug, Clone)]
pub struct OnePrincipalClientSubject {
    prefix: crate::McpPrefix,
    client_id: crate::McpPeerId,
    caller: SubjectPrincipal,
}

impl OnePrincipalClientSubject {
    pub fn new(prefix: &crate::McpPrefix, client_id: &crate::McpPeerId, caller: &SubjectPrincipal) -> Self {
        Self {
            prefix: prefix.clone(),
            client_id: client_id.clone(),
            caller: caller.clone(),
        }
    }
}

impl std::fmt::Display for OnePrincipalClientSubject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}.v1.client.{}.{}.>",
            self.prefix.as_str(),
            self.client_id.as_str(),
            self.caller
        )
    }
}

impl super::super::markers::Subscribable for OnePrincipalClientSubject {}
