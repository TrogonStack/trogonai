//! Joins project/owner standing with the provider-account claim.
//!
//! Project activity and owner access belong to the hierarchy and project
//! authorities. Account binding belongs to the ProviderAccountClaim history.
//! Neither half may be inferred from the other, and a released claim or a
//! claim held by another Connection withdraws admission.

use trogonai_proto::connections::account_claims::v1alpha1::ProviderAccountClaimLifecycle;

use super::facts::{AccountClaimQuery, AdmissionError, OwnerStanding};
use super::ports::{AccountClaimSource, OwnerQuery, OwnerStandingSource, ProjectStandingSource};

/// Composes the separate project/owner and account-claim authorities.
#[derive(Clone)]
pub struct AccountBoundStanding<P, A> {
    projects: P,
    claims: A,
}

impl<P, A> AccountBoundStanding<P, A> {
    pub fn new(projects: P, claims: A) -> Self {
        Self { projects, claims }
    }
}

/// Decorates an existing owner/project source with the account-claim check.
///
/// A source that already reports `account_bound: false` stays denied. A source
/// that reports it true is still checked against the claim history, so a
/// project/owner adapter cannot accidentally assert account binding.
#[derive(Clone)]
pub struct AccountBoundOwner<O, A> {
    owners: O,
    claims: A,
}

impl<O, A> AccountBoundOwner<O, A> {
    pub fn new(owners: O, claims: A) -> Self {
        Self { owners, claims }
    }
}

impl<O, A> OwnerStandingSource for AccountBoundOwner<O, A>
where
    O: OwnerStandingSource,
    A: AccountClaimSource,
{
    async fn owner(&self, query: OwnerQuery) -> Result<OwnerStanding, AdmissionError> {
        let standing = self.owners.owner(query.clone()).await?;
        if !standing.account_bound {
            return Ok(standing);
        }
        Ok(OwnerStanding {
            account_bound: account_bound(&self.claims, &query).await?,
            ..standing
        })
    }
}

impl<P, A> OwnerStandingSource for AccountBoundStanding<P, A>
where
    P: ProjectStandingSource,
    A: AccountClaimSource,
{
    async fn owner(&self, query: OwnerQuery) -> Result<OwnerStanding, AdmissionError> {
        let project = self.projects.project_standing(&query).await?;
        let account_bound = account_bound(&self.claims, &query).await?;
        Ok(OwnerStanding {
            project_active: project.project_active,
            owner_access: project.owner_access,
            account_bound,
        })
    }
}

async fn account_bound<A>(claims: &A, query: &OwnerQuery) -> Result<bool, AdmissionError>
where
    A: AccountClaimSource,
{
    let Some(account) = query.provider_account.as_ref() else {
        if query.account_claim_id.is_some() {
            return Err(AdmissionError::Denied("unexpected account claim"));
        }
        return Ok(true);
    };
    let claim_id = query
        .account_claim_id
        .clone()
        .ok_or(AdmissionError::Denied("account claim"))?;
    let connection_id = query
        .connection_ref
        .connection_id
        .as_option()
        .ok_or(AdmissionError::Denied("connection id"))?;
    let parent = query
        .connection_ref
        .resource_parent
        .as_option()
        .ok_or(AdmissionError::Denied("connection parent"))?;
    let claim = claims
        .claim(AccountClaimQuery {
            tenant_id: query.tenant_id.clone(),
            connection_ref: query.connection_ref.clone(),
            claim_id: claim_id.clone(),
            provider_account: account.clone(),
        })
        .await?;
    if claim.claim_id != claim_id
        || claim.stream_revision == 0
        || claim.lifecycle != ProviderAccountClaimLifecycle::Bound
        || claim.holder.as_ref() != Some(connection_id)
        || &claim.resource_parent != parent
        || account.fingerprint.as_option() != Some(&claim.fingerprint)
    {
        return Err(AdmissionError::Denied("account claim"));
    }
    Ok(true)
}
