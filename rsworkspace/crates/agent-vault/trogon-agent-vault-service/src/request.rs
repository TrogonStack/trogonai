//! What a caller submits. Secret values arrive as [`Plaintext`] and cards as a
//! [`CaptureHandle`]; the structs have no `Debug`, so a request cannot be
//! logged by accident.

use trogon_agent_vault_domain::domain::PostalAddress;

use crate::plaintext::{CaptureHandle, Plaintext};

pub struct AddLogin {
    pub vault_id: String,
    pub username: String,
    pub password: Plaintext,
    pub websites: Vec<String>,
    pub display_label: Option<String>,
    pub usage_hint: Option<String>,
}

pub struct AddEnvironmentSecret {
    pub vault_id: String,
    pub variable_name: String,
    pub value: Plaintext,
    pub label: Option<String>,
    pub usage_hint: Option<String>,
}

pub struct AddContact {
    pub vault_id: String,
    pub display_label: Option<String>,
    pub full_name: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Option<PostalAddress>,
    pub usage_hint: Option<String>,
}

pub struct AddPaymentCard {
    pub vault_id: String,
    pub capture_handle: CaptureHandle,
    pub nickname: Option<String>,
    pub cardholder_name: Option<String>,
    pub billing_address: Option<String>,
    pub usage_hint: Option<String>,
}

/// A card charge amount in the currency's minor unit.
pub struct ChargeAmount {
    pub amount_minor: u64,
    pub currency: String,
}
