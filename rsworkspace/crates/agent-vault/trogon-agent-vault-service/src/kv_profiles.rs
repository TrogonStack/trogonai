//! The profile store on a NATS key-value bucket.
//!
//! Each profile is one JSON document keyed by its profile id. Profiles are
//! personal data, so the bucket is separate from the events stream, which
//! never holds them.

use async_nats::jetstream::kv;
use futures::FutureExt;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use trogon_agent_vault_domain::domain::{PostalAddress, PostalAddressParts, ProfileId};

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
        postal_address: Option<AddressDocument>,
    },
}

/// The stored shape of a structured address.
#[derive(Serialize, Deserialize)]
struct AddressDocument {
    #[serde(default)]
    lines: Vec<String>,
    locality: Option<String>,
    region: Option<String>,
    postal_code: Option<String>,
    country: Option<String>,
}

impl From<&PostalAddress> for AddressDocument {
    fn from(address: &PostalAddress) -> Self {
        Self {
            lines: address.lines().to_vec(),
            locality: address.locality().map(str::to_owned),
            region: address.region().map(str::to_owned),
            postal_code: address.postal_code().map(str::to_owned),
            country: address.country().map(|country| country.as_str().to_owned()),
        }
    }
}

impl TryFrom<AddressDocument> for PostalAddress {
    type Error = PortError;

    fn try_from(document: AddressDocument) -> Result<Self, PortError> {
        PostalAddress::parse(PostalAddressParts {
            lines: document.lines,
            locality: document.locality,
            region: document.region,
            postal_code: document.postal_code,
            country_code: document.country,
        })
        .map_err(|error| PortError::Rejected(format!("stored address: {error}")))
    }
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
                postal_address: address.as_ref().map(AddressDocument::from),
            },
        }
    }
}

impl TryFrom<Document> for Profile {
    type Error = PortError;

    fn try_from(document: Document) -> Result<Self, PortError> {
        Ok(match document {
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
                postal_address,
            } => Self::Contact {
                display_label,
                full_name,
                email,
                phone,
                address: postal_address.map(PostalAddress::try_from).transpose()?,
            },
        })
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
            Ok(Some(document.try_into()?))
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
