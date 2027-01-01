//! Bind one verified provider account to its immutable connection history.
use async_nats::jetstream;
use trogon_connector_control::provider_account_claims::{
    BindProviderAccount, HoldProviderAccount, ProviderAccountClaimStore, ReholdProviderAccount, ReleaseProviderAccount,
    claim_id_for_fingerprint,
};
use trogon_decider_runtime::CommandId;
use trogonai_connections_proto::{account_claims::v1alpha1 as rpc, connections::state::v1alpha1::Connection};
use uuid::Uuid;

#[derive(Clone)]
pub(super) struct Claim {
    store: ProviderAccountClaimStore,
    command: rpc::HoldProviderAccount,
}

fn command() -> CommandId {
    CommandId::new(Uuid::new_v4())
}

impl Claim {
    pub async fn open(js: &jetstream::Context, connection: &Connection) -> Result<Self, ()> {
        let fingerprint = connection
            .authorization
            .provider_account
            .fingerprint
            .as_option()
            .cloned()
            .ok_or(())?;
        let id = claim_id_for_fingerprint(&fingerprint).ok_or(())?;
        if connection.authorization.account_claim_id.as_option() != Some(&id) {
            return Err(());
        }
        let store = ProviderAccountClaimStore::new(
            js.clone(),
            js.get_stream("PROVIDER_CLAIMS").await.map_err(|_| ())?,
            js.get_key_value("PROVIDER_CLAIM_SNAPSHOTS").await.map_err(|_| ())?,
            "providerclaims",
            &connection.resource_parent,
        )
        .map_err(|_| ())?;
        Ok(Self {
            store,
            command: rpc::HoldProviderAccount {
                fingerprint: fingerprint.into(),
                claim_id: id.into(),
                connection_id: connection.id.clone(),
                resource_parent: connection.resource_parent.clone(),
                attempt_id: connection.authorization.attempt_id.clone(),
            },
        })
    }

    pub async fn bind(&self) -> Result<(), ()> {
        let (prior, revision) = self.store.load(&self.command.claim_id.value).await.map_err(|_| ())?;
        let held = match (prior.lifecycle(), revision) {
            (None, None) => {
                self.store
                    .hold(
                        command(),
                        &HoldProviderAccount::try_from(self.command.clone()).map_err(|_| ())?,
                    )
                    .await
            }
            (Some(rpc::ProviderAccountClaimLifecycle::Released), Some(revision)) => {
                self.store
                    .rehold(
                        command(),
                        &ReholdProviderAccount::try_from(self.command.clone()).map_err(|_| ())?,
                        revision,
                    )
                    .await
            }
            _ => return Err(()),
        }
        .map_err(|_| ())?;
        let bind = BindProviderAccount::try_from(rpc::BindProviderAccount {
            claim_id: self.command.claim_id.clone(),
            connection_id: self.command.connection_id.clone(),
            resource_parent: self.command.resource_parent.clone(),
        })
        .map_err(|_| ())?;
        self.store.bind(command(), &bind, held).await.map_err(|_| ())?;
        Ok(())
    }

    pub async fn verify(&self) -> Result<(), ()> {
        let (state, _) = self.store.load(&self.command.claim_id.value).await.map_err(|_| ())?;
        let current = state.present().ok_or(())?;
        (state.lifecycle() == Some(rpc::ProviderAccountClaimLifecycle::Bound)
            && current.holder == self.command.connection_id
            && current.fingerprint == self.command.fingerprint
            && current.resource_parent == self.command.resource_parent)
            .then_some(())
            .ok_or(())
    }

    pub async fn release(&self) -> Result<(), ()> {
        let (state, revision) = self.store.load(&self.command.claim_id.value).await.map_err(|_| ())?;
        if state.lifecycle() == Some(rpc::ProviderAccountClaimLifecycle::Released) {
            return Ok(());
        }
        let release = ReleaseProviderAccount::try_from(rpc::ReleaseProviderAccount {
            claim_id: self.command.claim_id.clone(),
            connection_id: self.command.connection_id.clone(),
            resource_parent: self.command.resource_parent.clone(),
            reason: rpc::ProviderAccountReleaseReason::HolderRevoked.into(),
        })
        .map_err(|_| ())?;
        self.store
            .release(command(), &release, revision.ok_or(())?)
            .await
            .map_err(|_| ())?;
        Ok(())
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires isolated Docker JetStream"]
async fn account_claim_is_exclusive_durable_and_released_only_by_the_holder() {
    trogon_std::tls::install_default_crypto_provider();
    let (_server, _, client) = super::bus().await;
    let js = jetstream::new(client);
    crate::test_gateway_history::provision(&js, false).await.unwrap();
    let tenant = trogon_secrets_client::TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).unwrap();
    let (mut first, _) =
        trogon_model_access::test_gateway::account(&tenant, "project", super::PersonalProtocol::Responses);
    assert!(Claim::open(&js, &first).await.is_err());
    let authorization = first.authorization.get_or_insert_default();
    authorization.account_claim_id = claim_id_for_fingerprint(&authorization.provider_account.fingerprint)
        .unwrap()
        .into();
    let mut next = first.clone();
    next.id.get_or_insert_default().value = "second".into();
    let held = Claim::open(&js, &first).await.unwrap();
    let contender = Claim::open(&js, &next).await.unwrap();
    assert!(held.verify().await.is_err());
    Box::pin(held.bind()).await.unwrap();
    let resumed = Claim::open(&js, &first).await.unwrap();
    resumed.verify().await.unwrap();
    assert!(Box::pin(contender.bind()).await.is_err());
    assert!(Box::pin(contender.release()).await.is_err());
    assert!(contender.verify().await.is_err());
    Box::pin(resumed.release()).await.unwrap();
    assert!(held.verify().await.is_err());
    Box::pin(contender.bind()).await.unwrap();
    contender.verify().await.unwrap();
    assert!(held.verify().await.is_err());
    assert!(Box::pin(held.release()).await.is_err());
}
