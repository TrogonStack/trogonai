//! The profile store on a NATS key-value bucket.
//!
//! Each profile is one JSON document keyed by its profile id. Profiles are
//! personal data, so the bucket is separate from the events stream, which
//! never holds them.

use async_nats::jetstream::kv;
use futures::FutureExt;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use trogon_agent_vault_domain::domain::ProfileId;

use crate::ports::{PortError, Profile, ProfileStore};

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Document {
    Login {
        username: String,
        display_label: Option<String>,
    },
    PaymentCard {
        nickname: Option<String>,
        cardholder_name: Option<String>,
        billing_address: Option<String>,
    },
    Contact {
        display_label: Option<String>,
        full_name: Option<String>,
        email: Option<String>,
        phone: Option<String>,
        address: Option<String>,
    },
}

impl From<Profile> for Document {
    fn from(profile: Profile) -> Self {
        match profile {
            Profile::Login {
                username,
                display_label,
            } => Self::Login {
                username,
                display_label,
            },
            Profile::PaymentCard {
                nickname,
                cardholder_name,
                billing_address,
            } => Self::PaymentCard {
                nickname,
                cardholder_name,
                billing_address,
            },
            Profile::Contact {
                display_label,
                full_name,
                email,
                phone,
                address,
            } => Self::Contact {
                display_label,
                full_name,
                email,
                phone,
                address,
            },
        }
    }
}

impl From<Document> for Profile {
    fn from(document: Document) -> Self {
        match document {
            Document::Login {
                username,
                display_label,
            } => Self::Login {
                username,
                display_label,
            },
            Document::PaymentCard {
                nickname,
                cardholder_name,
                billing_address,
            } => Self::PaymentCard {
                nickname,
                cardholder_name,
                billing_address,
            },
            Document::Contact {
                display_label,
                full_name,
                email,
                phone,
                address,
            } => Self::Contact {
                display_label,
                full_name,
                email,
                phone,
                address,
            },
        }
    }
}

/// [`ProfileStore`] over a JetStream key-value bucket.
#[derive(Clone)]
pub struct KvProfileStore {
    bucket: kv::Store,
}

impl KvProfileStore {
    pub fn new(bucket: kv::Store) -> Self {
        Self { bucket }
    }
}

fn unavailable(error: impl std::fmt::Display) -> PortError {
    PortError::Unavailable(format!("profile bucket: {error}"))
}

impl ProfileStore for KvProfileStore {
    fn put<'a>(&'a self, profile_id: &'a ProfileId, profile: Profile) -> BoxFuture<'a, Result<(), PortError>> {
        async move {
            let body = serde_json::to_vec(&Document::from(profile))
                .map_err(|error| PortError::Rejected(format!("profile document: {error}")))?;
            self.bucket
                .put(profile_id.as_str(), body.into())
                .await
                .map_err(unavailable)?;
            Ok(())
        }
        .boxed()
    }

    fn get<'a>(&'a self, profile_id: &'a ProfileId) -> BoxFuture<'a, Result<Option<Profile>, PortError>> {
        async move {
            let Some(body) = self.bucket.get(profile_id.as_str()).await.map_err(unavailable)? else {
                return Ok(None);
            };
            let document: Document = serde_json::from_slice(&body)
                .map_err(|error| PortError::Rejected(format!("profile document: {error}")))?;
            Ok(Some(document.into()))
        }
        .boxed()
    }

    fn delete<'a>(&'a self, profile_id: &'a ProfileId) -> BoxFuture<'a, Result<(), PortError>> {
        async move {
            self.bucket.purge(profile_id.as_str()).await.map_err(unavailable)?;
            Ok(())
        }
        .boxed()
    }
}
