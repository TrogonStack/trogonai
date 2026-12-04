use std::io;

use trogon_sandbox_contract::{LeaseId, SandboxId, TenantId};

use crate::oidc_signer::OidcSigner;

/// This running proxy process's own identity, used to mint the `iss`/`sub`/
/// `tenant_id`/`lease_id` claims of every [`trogon_sandbox_contract::OidcToken`]
/// minted for a `Forward` domain rule's matched requests. Deliberately
/// separate from [`RequestForward`](trogon_sandbox_contract::RequestForward) (see that type's doc comment): a
/// `NetworkPolicy` is author-declared and can be reused across many leases,
/// while these fields are this specific running process's runtime context.
pub struct OidcIdentityContext {
    pub signer: OidcSigner,
    pub issuer: String,
    pub subject: SandboxId,
    pub tenant_id: TenantId,
    pub lease_id: LeaseId,
}

impl OidcIdentityContext {
    /// An identity for a process that was given none, minting under placeholder
    /// claims. The caller supplies the signer.
    pub fn unconfigured(signer: OidcSigner, issuer: &str) -> io::Result<Self> {
        const PLACEHOLDER: &str = "unconfigured";
        Ok(Self {
            signer,
            issuer: issuer.to_string(),
            subject: SandboxId::new(PLACEHOLDER).map_err(io::Error::other)?,
            tenant_id: TenantId::new(PLACEHOLDER).map_err(io::Error::other)?,
            lease_id: LeaseId::new(PLACEHOLDER),
        })
    }
}
