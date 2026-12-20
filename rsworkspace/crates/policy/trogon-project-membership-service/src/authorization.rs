//! Which kind of principal may send which command, and that a grant or revoke
//! names its sender as the actor. Whether the actor is an administrator is the
//! decider's rule, decided against the replayed stream.

use trogon_decider_runtime::{AuthorizationDeniedError, CommandAuthorizer, CommandPrincipal};
use trogon_identity_types::PrincipalKind;
use trogon_project_membership_domain::{EstablishProjectMembership, GrantProjectRole, RevokeProjectRole};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// A person acting for themselves.
    Person,
    /// The platform process that applies project creation.
    Service,
}

impl Role {
    const fn admits(self, kind: PrincipalKind) -> bool {
        matches!(
            (self, kind),
            (Self::Person, PrincipalKind::Person) | (Self::Service, PrincipalKind::Service)
        )
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Person => "a person",
            Self::Service => "the service",
        }
    }
}

pub trait MembershipCommand {
    const ROLE: Role;

    /// The principal id the command says it acts as. The sender must be it.
    fn acts_as(&self) -> Option<&str> {
        None
    }
}

impl MembershipCommand for EstablishProjectMembership {
    const ROLE: Role = Role::Service;
}

impl MembershipCommand for GrantProjectRole {
    const ROLE: Role = Role::Person;

    fn acts_as(&self) -> Option<&str> {
        Some(self.granted_by.as_str())
    }
}

impl MembershipCommand for RevokeProjectRole {
    const ROLE: Role = Role::Person;

    fn acts_as(&self) -> Option<&str> {
        Some(self.revoked_by.as_str())
    }
}

pub struct MembershipAuthorizer;

impl<C: MembershipCommand> CommandAuthorizer<C> for MembershipAuthorizer {
    fn authorize(&self, principal: &CommandPrincipal, command: &C) -> Result<(), AuthorizationDeniedError> {
        if !C::ROLE.admits(principal.kind()) {
            return Err(AuthorizationDeniedError::new(format!(
                "this command is sent by {}",
                C::ROLE.label()
            )));
        }
        match command.acts_as() {
            Some(claimed) if claimed != principal.id().as_str() => {
                Err(AuthorizationDeniedError::new("the command names another principal"))
            }
            _ => Ok(()),
        }
    }
}
