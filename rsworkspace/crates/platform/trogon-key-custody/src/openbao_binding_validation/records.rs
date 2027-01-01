//! Durable records for OpenBao binding validation.
//!
//! These records live in protected custody storage, never in the registration
//! event stream or the rebuildable projection. A receipt is only a reference
//! to the immutable record created after a successful live validation.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::Enumeration as _;
use serde::{Deserialize, Serialize};
use trogon_key_management::{KeyCapability, KeyRef};
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

mod constants;

pub(crate) use constants::RECORD_SCHEMA_VERSION;

/// Identifies one immutable record in protected binding storage.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProtectedBindingRecordKey {
    ValidationReceipt(String),
    BindingLocator(String),
    BackendIdentity(String),
}

impl ProtectedBindingRecordKey {
    pub fn validation_receipt(validation_id: impl Into<String>) -> Self {
        Self::ValidationReceipt(validation_id.into())
    }

    pub fn binding_locator(key_ref: &KeyRef) -> Self {
        Self::BindingLocator(key_ref.as_str().to_owned())
    }

    pub fn backend_identity(key_backend_id: &str) -> Self {
        Self::BackendIdentity(key_backend_id.to_owned())
    }

    pub(crate) fn storage_suffix(&self) -> String {
        match self {
            Self::ValidationReceipt(id) => format!("receipt.{}", encode(id)),
            Self::BindingLocator(key_ref) => format!("locator.{}", encode(key_ref)),
            Self::BackendIdentity(key_backend_id) => format!("backend.{}", encode(key_backend_id)),
        }
    }
}

fn encode(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(value.as_bytes())
}

/// Immutable proof that one exact binding passed a live OpenBao validation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ValidationReceiptRecord {
    pub(crate) schema_version: u32,
    pub(crate) validation_id: String,
    pub(crate) key_ref: String,
    pub(crate) key_backend_id: String,
    pub(crate) registration_revision: u64,
    pub(crate) tenant: String,
    pub(crate) purpose: String,
    pub(crate) locator: Vec<u8>,
    pub(crate) required_capabilities: Vec<i32>,
    pub(crate) endpoint: String,
    pub(crate) namespace: Option<String>,
    pub(crate) transit_mount: String,
    pub(crate) key_path: String,
    pub(crate) backend_cluster_id: String,
    pub(crate) backend_version: String,
    pub(crate) key_type: String,
    pub(crate) key_version: u64,
    pub(crate) challenge_binding: Vec<u8>,
}

impl ValidationReceiptRecord {
    pub(crate) fn capabilities(&self) -> Option<Vec<KeyCapability>> {
        self.required_capabilities
            .iter()
            .map(|value| match pb::KeyCapability::from_i32(*value) {
                Some(pb::KeyCapability::EnvelopeWrapping) => Some(KeyCapability::EnvelopeWrapping),
                Some(pb::KeyCapability::JwsSigning) => Some(KeyCapability::JwsSigning),
                _ => None,
            })
            .collect()
    }
}

/// The owner read-back copy of the exact provider locator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BindingLocatorRecord {
    pub(crate) schema_version: u32,
    pub(crate) key_ref: String,
    pub(crate) key_backend_id: String,
    pub(crate) tenant: String,
    pub(crate) purpose: String,
    pub(crate) locator: Vec<u8>,
}

/// The first observed OpenBao cluster identity for a registration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BackendIdentityRecord {
    pub(crate) schema_version: u32,
    pub(crate) key_backend_id: String,
    pub(crate) cluster_id: String,
    pub(crate) first_observed_version: String,
}

pub(crate) fn capability_values(capabilities: &[KeyCapability]) -> Vec<i32> {
    capabilities
        .iter()
        .map(|capability| match capability {
            KeyCapability::EnvelopeWrapping => pb::KeyCapability::EnvelopeWrapping.to_i32(),
            KeyCapability::JwsSigning => pb::KeyCapability::JwsSigning.to_i32(),
        })
        .collect()
}
