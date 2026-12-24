//! Keep just the original request ID. Deriving the resource name again with
//! the authenticated principal prevents a copied row selecting somebody
//! else's connection. A terminal connection can be replaced using CAS.
use async_nats::jetstream::{self, kv, stream};
use buffa::Message as _;
use sha2::{Digest as _, Sha256};

use super::{
    ConnectionResourceName, ConsentAction, ConsentContext, ConsentMutationKey, Error, Uuid,
    constants::PERSONAL_LINKS_BUCKET, types,
};

pub(super) struct Links {
    store: kv::Store,
    key: String,
    revision: Option<u64>,
    pub(super) resource: Option<ConnectionResourceName>,
}

fn key(
    context: &ConsentContext,
    parent: &types::ProjectResourceParent,
    release: &types::ConnectorReleaseRef,
    profile: &super::Profile,
) -> String {
    let mut digest = Sha256::new();
    // Preserve existing links for the default account when adding other accounts.
    if let Some(slot) = profile.named_slot() {
        digest.update(b"model.oauth.personal-link.v2\0");
        digest.update(slot.as_bytes());
        digest.update([0]);
    } else {
        digest.update(b"model.oauth.personal-link.v1\0");
    }
    digest.update(
        ConsentMutationKey::new(context, ConsentAction::StartConnect, parent, "")
            .storage_key()
            .as_bytes(),
    );
    digest.update(release.encode_to_vec());
    hex::encode(digest.finalize())
}

pub(super) fn resource(
    context: &ConsentContext,
    parent: &types::ProjectResourceParent,
    bytes: &[u8],
) -> Result<ConnectionResourceName, Error> {
    let request_id = std::str::from_utf8(bytes).map_err(|_| Error::Invalid)?;
    let id = Uuid::parse_str(request_id).map_err(|_| Error::Invalid)?;
    if id.get_version_num() != 4 || id.to_string() != request_id {
        return Err(Error::Invalid);
    }
    let key = ConsentMutationKey::new(context, ConsentAction::StartConnect, parent, request_id);
    Ok(ConnectionResourceName {
        resource_parent: parent.clone().into(),
        connection_id: key.new_connection_id().ok_or(Error::Invalid)?.into(),
    })
}

impl Links {
    pub(super) async fn store(client: &async_nats::Client) -> Result<kv::Store, Error> {
        let store = jetstream::new(client.clone())
            .get_key_value(PERSONAL_LINKS_BUCKET)
            .await
            .map_err(|_| Error::Unavailable)?;
        let config = &store.stream.cached_info().config;
        if config.storage != stream::StorageType::File
            || !config.max_age.is_zero()
            || config.max_bytes > 0
            || config.max_messages > 0
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        {
            return Err(Error::Unavailable);
        }
        Ok(store)
    }

    pub(super) async fn open(
        store: kv::Store,
        context: &ConsentContext,
        parent: &types::ProjectResourceParent,
        release: &types::ConnectorReleaseRef,
        profile: &super::Profile,
    ) -> Result<Self, Error> {
        let key = key(context, parent, release, profile);
        let entry = store.entry(&key).await.map_err(|_| Error::Unavailable)?;
        let (revision, resource) = match entry {
            None => (None, None),
            Some(entry) if entry.operation == kv::Operation::Put => {
                (Some(entry.revision), Some(resource(context, parent, &entry.value)?))
            }
            Some(_) => return Err(Error::Unavailable),
        };
        Ok(Self {
            store,
            key,
            revision,
            resource,
        })
    }

    pub(super) async fn pin(&self, request_id: &str) -> Result<(), Error> {
        let value = request_id.to_owned().into();
        match self.revision {
            None => self
                .store
                .create(&self.key, value)
                .await
                .map(|_| ())
                .map_err(|error| match error.kind() {
                    kv::CreateErrorKind::AlreadyExists => Error::Conflict,
                    _ => Error::Unavailable,
                }),
            Some(revision) => self
                .store
                .update(&self.key, value, revision)
                .await
                .map(|_| ())
                .map_err(|error| match error.kind() {
                    kv::UpdateErrorKind::WrongLastRevision => Error::Conflict,
                    _ => Error::Unavailable,
                }),
        }
    }
}
