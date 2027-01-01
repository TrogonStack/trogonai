//! Who may send which Files command (ADR#0108, section 5). Every Files command
//! comes from one service principal: Board asks for imports and reads them, the
//! Files worker records attempt results, and the Files sweeper abandons stuck
//! attempts. The authorizer checks the principal's kind and id against the role
//! the command type requires; it reads no claims and no command fields.

use trogon_decider_runtime::{
    AuthorizationDeniedError, CommandAuthorizer, CommandPrincipal, PrincipalId, PrincipalKind,
};

use crate::commands::{
    AbandonFileImportAttempt, ImportFile, RecordFileFetchFailure, RecordFileStored, RetryFileImport,
    StartFileImportAttempt,
};
use crate::queries::GetFileImport;

/// The service roles that may talk to Files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilesRole {
    /// Board's service principal: requests, retries and reads imports.
    Board,
    /// The Files import worker: starts attempts and records their results.
    Worker,
    /// The Files orphan sweeper: abandons attempts that recorded no result.
    Sweeper,
}

impl FilesRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Board => "board",
            Self::Worker => "worker",
            Self::Sweeper => "sweeper",
        }
    }
}

/// A Files command or query, with the one role allowed to send it.
pub trait FilesCommand {
    const REQUIRED_ROLE: FilesRole;
}

impl FilesCommand for ImportFile {
    const REQUIRED_ROLE: FilesRole = FilesRole::Board;
}

impl FilesCommand for RetryFileImport {
    const REQUIRED_ROLE: FilesRole = FilesRole::Board;
}

impl FilesCommand for GetFileImport {
    const REQUIRED_ROLE: FilesRole = FilesRole::Board;
}

impl FilesCommand for StartFileImportAttempt {
    const REQUIRED_ROLE: FilesRole = FilesRole::Worker;
}

impl FilesCommand for RecordFileStored {
    const REQUIRED_ROLE: FilesRole = FilesRole::Worker;
}

impl FilesCommand for RecordFileFetchFailure {
    const REQUIRED_ROLE: FilesRole = FilesRole::Worker;
}

impl FilesCommand for AbandonFileImportAttempt {
    const REQUIRED_ROLE: FilesRole = FilesRole::Sweeper;
}

/// The service principal id that holds each role, from deployment
/// configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesPrincipals {
    pub board: PrincipalId,
    pub worker: PrincipalId,
    pub sweeper: PrincipalId,
}

impl FilesPrincipals {
    pub fn for_role(&self, role: FilesRole) -> &PrincipalId {
        match role {
            FilesRole::Board => &self.board,
            FilesRole::Worker => &self.worker,
            FilesRole::Sweeper => &self.sweeper,
        }
    }
}

/// Admits a command only from the service principal that holds its role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileImportAuthorizer {
    principals: FilesPrincipals,
}

impl FileImportAuthorizer {
    pub fn new(principals: FilesPrincipals) -> Self {
        Self { principals }
    }

    /// Checks the caller's role before returning a command construction refusal.
    pub fn authorize_command<C: FilesCommand>(
        &self,
        principal: &CommandPrincipal,
    ) -> Result<(), AuthorizationDeniedError> {
        if principal.kind() != PrincipalKind::Service {
            return Err(AuthorizationDeniedError::new(
                "files commands are accepted only from service principals",
            ));
        }
        if principal.id() != self.principals.for_role(C::REQUIRED_ROLE) {
            return Err(AuthorizationDeniedError::new(format!(
                "principal does not hold the files {} role",
                C::REQUIRED_ROLE.as_str()
            )));
        }
        Ok(())
    }
}

impl<C: FilesCommand> CommandAuthorizer<C> for FileImportAuthorizer {
    fn authorize(&self, principal: &CommandPrincipal, _command: &C) -> Result<(), AuthorizationDeniedError> {
        self.authorize_command::<C>(principal)
    }
}

#[cfg(test)]
mod tests;
