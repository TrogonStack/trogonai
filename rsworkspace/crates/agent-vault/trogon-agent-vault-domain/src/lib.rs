//! Agent Vault domain (ADR#0119): person-owned items an agent uses without ever
//! holding the plaintext. Four decider streams (vault, item, grant, attempt),
//! their value objects, the evidence cross-stream commands carry, and pure
//! read-model folds.
//!
//! The crate holds no plaintext, PAN, CVV or profile field value anywhere. A
//! secret is named by a [`domain::SecretRef`], a card by a
//! [`domain::ProcessorTokenRef`], a contact by a [`domain::ProfileId`].
//!
//! Authorization is the service layer's job: it maps each command to the role
//! that may send it, as `trogon-files-domain` does with
//! `trogon_decider_runtime::CommandAuthorizer`.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

pub mod attempt;
pub mod constants;
pub mod domain;
pub mod evidence;
pub mod grant;
pub mod item;
pub mod read_models;
pub mod vault;

#[cfg(test)]
mod test_support;

/// Structural check that no event, state or view can carry plaintext: every
/// field name in their debug output is checked against a deny-list of names a
/// secret value would travel under.
#[cfg(test)]
mod no_plaintext {
    use crate::read_models::{ItemRow, VaultItemList};
    use crate::test_support::*;

    const DENIED: &[&str] = &[
        "password",
        "plaintext",
        "cvv",
        "cvc",
        "card_number",
        "pan",
        "secret_value",
        "env_value",
        "value_plain",
        "private_key",
        "token_value",
    ];

    fn identifiers(dump: &str) -> Vec<String> {
        dump.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| !word.is_empty())
            .map(str::to_ascii_lowercase)
            .collect()
    }

    fn assert_clean(label: &str, dump: &str) {
        for word in identifiers(dump) {
            assert!(!DENIED.contains(&word.as_str()), "{label} carries a field named {word}");
        }
    }

    #[test]
    fn events_states_and_views_have_no_field_that_could_hold_plaintext() {
        let login = item(1);
        let env = item(2);
        let card = item(3);
        let item_events: Vec<_> = active_login(&login)
            .into_iter()
            .chain(active_env(&env, "OPENAI_API_KEY"))
            .chain(active_card(&card))
            .chain([secret_replaced(&login, 2)])
            .collect();
        assert_clean("item events", &format!("{item_events:?}"));
        let state = item_with(active_login(&login));
        assert_clean("item state", &format!("{state:?}"));
        let vault = vault_with([opened(), admitted(&login, crate::domain::ItemKind::Login, None)]);
        assert_clean("vault state", &format!("{vault:?}"));
        let attempt_events = [
            started(&attempt(1), &login, crate::domain::UseKind::LoginSignIn),
            signed_in(&attempt(1), &login),
        ];
        assert_clean("attempt events", &format!("{attempt_events:?}"));
        let mut list = VaultItemList::default();
        for event in &item_events {
            list.apply(event).unwrap();
        }
        let rows: Vec<ItemRow> = list.rows();
        assert_clean("item rows", &format!("{rows:?}"));
    }

    #[test]
    fn the_deny_list_catches_a_leaking_name() {
        assert!(identifiers("Login { password: 1 }").contains(&"password".to_string()));
    }
}
