//! Joins Connector history readers with the owner/account authority.
//!
//! The generic join is always available. The concrete JetStream reader for
//! the Connector control histories lives in `connector_runtime` behind the
//! `connector-authority` feature.

use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connections_proto::connections::v1alpha1::{authentication, user_exchange_grant};

use super::facts::{AdmissionError, ConnectionObservation, ConnectionStanding, LinkedGrantStanding};
use super::ports::{ConnectionHistory, ConnectionStandingSource, OwnerQuery, OwnerStandingSource};

/// Joins the Connector history readers with the separate owner authority.
pub struct ConnectorStanding<H, O> {
    history: H,
    owners: O,
}

impl<H, O> ConnectorStanding<H, O> {
    pub fn new(history: H, owners: O) -> Self {
        Self { history, owners }
    }
}

impl<H, O> ConnectionStandingSource for ConnectorStanding<H, O>
where
    H: ConnectionHistory,
    O: OwnerStandingSource,
{
    async fn standing(
        &self,
        tenant_id: &NodeId,
        reference: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionRef,
    ) -> Result<ConnectionStanding, AdmissionError> {
        let connection = self.history.connection(reference).await?;
        let release_ref = connection
            .connection_ref
            .connector_release_ref
            .as_option()
            .ok_or(AdmissionError::Denied("connection release"))?;
        let release = self.history.release(release_ref).await?;
        let app = match connection.provider_app_ref.as_ref() {
            Some(app_ref) => Some(self.history.app(app_ref).await?),
            None => None,
        };
        let owner = self
            .owners
            .owner(OwnerQuery {
                tenant_id: tenant_id.clone(),
                connection_ref: reference.clone(),
                owner: connection.owner.clone(),
                provider_account: connection.authorization.provider_account.as_option().cloned(),
                account_claim_id: connection.authorization.account_claim_id.as_option().cloned(),
            })
            .await?;
        let linked_grant = self.linked_grant(tenant_id, &connection).await?;
        Ok(ConnectionStanding {
            connection,
            release,
            app,
            owner,
            linked_grant,
        })
    }
}

impl<H, O> ConnectorStanding<H, O>
where
    H: ConnectionHistory,
    O: OwnerStandingSource,
{
    async fn linked_grant(
        &self,
        tenant_id: &NodeId,
        connection: &ConnectionObservation,
    ) -> Result<Option<LinkedGrantStanding>, AdmissionError> {
        let Some(authentication::Method::UserExchange(exchange)) =
            connection.configuration.authentication.method.as_ref()
        else {
            return Ok(None);
        };
        let Some(user_exchange_grant::SubjectSource::LinkedGrant(linked_ref)) = exchange.subject_source.as_ref() else {
            return Ok(None);
        };
        let linked = self.history.connection(linked_ref).await?;
        let release_ref = linked
            .connection_ref
            .connector_release_ref
            .as_option()
            .ok_or(AdmissionError::Denied("linked release"))?;
        let release = self.history.release(release_ref).await?;
        let app = match linked.provider_app_ref.as_ref() {
            Some(app_ref) => Some(self.history.app(app_ref).await?),
            None => None,
        };
        let owner_standing = self
            .owners
            .owner(OwnerQuery {
                tenant_id: tenant_id.clone(),
                connection_ref: linked_ref.as_ref().clone(),
                owner: linked.owner.clone(),
                provider_account: linked.authorization.provider_account.as_option().cloned(),
                account_claim_id: linked.authorization.account_claim_id.as_option().cloned(),
            })
            .await?;
        Ok(Some(LinkedGrantStanding {
            connection_ref: linked.connection_ref,
            authorization_generation: linked.authorization.authorization_generation,
            lifecycle: linked.lifecycle,
            release_standing: release.standing,
            app_lifecycle: app.map(|app| app.lifecycle),
            owner: linked.owner,
            owner_standing,
            bindings: linked.authorization.bindings,
        }))
    }
}
