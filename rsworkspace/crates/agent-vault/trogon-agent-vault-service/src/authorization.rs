//! Which kind of principal may send which command (ADR#0116 section 7).
//!
//! The kind is a coarse gate checked before the stream is read. Who owns what
//! is checked by the evidence the service builds from replayed state, and by
//! the deciders, never here: the authorizer sees no stream state.

use trogon_agent_vault_domain::attempt::{
    ClaimVaultUseAttempt, CompleteContactFill, CompleteEnvironmentSecretBind, CompleteLoginSignIn,
    CompletePaymentCardCharge, RequestVaultItemUse,
};
use trogon_agent_vault_domain::grant::{GrantVaultUse, RevokeVaultUseGrant};
use trogon_agent_vault_domain::item::{
    ActivateVaultItem, AddContact, AddEnvironmentSecret, AddLogin, AddPaymentCard, ClaimPaymentCardEffect,
    CompleteCardReplacement, CompleteVaultItemDestruction, DestroyVaultItem, DisableVaultItem, EnableVaultItem,
    RecordPaymentCardVerification, ReplacePaymentCard, ReplaceVaultItemSecret, ReviseVaultItemHint,
    StoreVaultItemSecret, TokenizePaymentCard, TokenizeReplacementCard, VerifyReplacementCard,
};
use trogon_agent_vault_domain::vault::{AdmitVaultItem, CloseAgentVault, Closer, OpenAgentVault, ReleaseVaultItem};
use trogon_decider_runtime::{AuthorizationDeniedError, CommandAuthorizer, CommandPrincipal};
use trogon_identity_types::PrincipalKind;

/// The principal kinds a command accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The owner, or a project administrator where the domain allows one.
    Person,
    /// The service itself, for the steps a processor performs.
    Service,
    /// Either of the above: compensation the service runs for a person, or
    /// the owner's own destroy.
    PersonOrService,
    /// The agent that holds the grant.
    Agent,
}

impl Role {
    const fn admits(self, kind: PrincipalKind) -> bool {
        matches!(
            (self, kind),
            (Self::Person, PrincipalKind::Person)
                | (Self::Service, PrincipalKind::Service)
                | (Self::PersonOrService, PrincipalKind::Person | PrincipalKind::Service)
                | (Self::Agent, PrincipalKind::Agent)
        )
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Person => "a person",
            Self::Service => "the service",
            Self::PersonOrService => "a person or the service",
            Self::Agent => "an agent",
        }
    }
}

/// A command the authorizer can place.
pub trait VaultCommand {
    const ROLE: Role;

    /// The principal id the command says it acts as, where it names one. The
    /// sender must be that principal.
    fn acts_as(&self) -> Option<&str> {
        None
    }
}

macro_rules! roles {
    ($($role:ident: $($command:ty),+;)+) => {
        $($(impl VaultCommand for $command {
            const ROLE: Role = Role::$role;
        })+)+
    };
}

roles! {
    Person: OpenAgentVault, GrantVaultUse, RevokeVaultUseGrant, AddLogin, AddPaymentCard, AddContact,
        AddEnvironmentSecret, ReviseVaultItemHint, DisableVaultItem, EnableVaultItem, ReplacePaymentCard;
    PersonOrService: ReleaseVaultItem, DestroyVaultItem;
    Service: StoreVaultItemSecret, ReplaceVaultItemSecret, TokenizePaymentCard, RecordPaymentCardVerification,
        ActivateVaultItem, CompleteVaultItemDestruction, CompleteLoginSignIn, CompleteEnvironmentSecretBind,
        CompleteContactFill, CompletePaymentCardCharge, ClaimVaultUseAttempt, ClaimPaymentCardEffect,
        TokenizeReplacementCard, VerifyReplacementCard, CompleteCardReplacement;
}

/// The denial reason a person-facing refusal carries.
pub struct VaultAuthorizer;

impl<C: VaultCommand> CommandAuthorizer<C> for VaultAuthorizer {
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

impl VaultCommand for AdmitVaultItem {
    const ROLE: Role = Role::Person;

    fn acts_as(&self) -> Option<&str> {
        Some(self.owner.as_str())
    }
}

impl VaultCommand for CloseAgentVault {
    const ROLE: Role = Role::Person;

    fn acts_as(&self) -> Option<&str> {
        Some(match &self.closer {
            Closer::Owner(id) | Closer::ProjectAdministrator(id) => id.as_str(),
        })
    }
}

impl VaultCommand for RequestVaultItemUse {
    const ROLE: Role = Role::Agent;

    fn acts_as(&self) -> Option<&str> {
        Some(self.evidence.agent_id().as_str())
    }
}
