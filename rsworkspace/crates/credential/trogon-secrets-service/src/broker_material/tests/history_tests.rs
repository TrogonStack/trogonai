use std::convert::Infallible;

use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialKind, CredentialLifecycle, CredentialPurpose};

use super::*;

fn credential() -> AuthoritativeCredential {
    AuthoritativeCredential {
        secret_ref: secret_ref(),
        kind: CredentialKind::OauthTokenSet,
        purpose: CredentialPurpose::Live,
        lifecycle: CredentialLifecycle::Active,
        current_version: SecretVersionRef {
            secret: buffa::MessageField::some(secret_ref()),
            version: 3,
        },
        bundle_generation: 7,
        last_fence: 4,
        unsettled_refresh: Some(UnsettledRefreshFacts {
            operation_id: "refresh-1".to_owned(),
            expected_bundle_generation: 7,
            fence: 5,
            outcome_unknown: true,
            sender_expires_at: None,
        }),
    }
}

struct FakeHistory {
    credential: Option<AuthoritativeCredential>,
}

impl AuthoritativeCredentialHistory for FakeHistory {
    type Error = Infallible;

    async fn load(&self, _secret_ref: &SecretRef) -> Result<Option<AuthoritativeCredential>, Self::Error> {
        Ok(self.credential.clone())
    }
}

#[tokio::test]
async fn history_overlays_the_single_flight_facts_before_the_store_read() {
    let bindings = HistoryCheckedBindings::new(
        FakeBindings {
            selected: SelectedCredential {
                seal_binding: seal_binding(7),
                ..selected()
            },
        },
        FakeHistory {
            credential: Some(credential()),
        },
    );
    let selected = bindings
        .select(&request(recipient(&recipient_key().public_key())))
        .await
        .expect("selected");
    assert_eq!(selected.bundle_generation, 7);
    assert_eq!(selected.last_fence, 4);
    assert!(selected.unsettled_refresh);
}

#[tokio::test]
async fn a_store_version_behind_the_history_is_stale() {
    let mut credential = credential();
    credential.current_version.version = 4;
    let bindings = HistoryCheckedBindings::new(
        FakeBindings { selected: selected() },
        FakeHistory {
            credential: Some(credential),
        },
    );
    assert_eq!(
        bindings
            .select(&request(recipient(&recipient_key().public_key())))
            .await
            .unwrap_err(),
        BindingError::Stale
    );
}

#[tokio::test]
async fn a_missing_history_stream_is_denied() {
    let bindings = HistoryCheckedBindings::new(FakeBindings { selected: selected() }, FakeHistory { credential: None });
    assert_eq!(
        bindings
            .select(&request(recipient(&recipient_key().public_key())))
            .await
            .unwrap_err(),
        BindingError::Denied
    );
}

#[tokio::test]
async fn a_non_token_set_history_is_denied() {
    let mut credential = credential();
    credential.kind = CredentialKind::ClientSecret;
    let bindings = HistoryCheckedBindings::new(
        FakeBindings { selected: selected() },
        FakeHistory {
            credential: Some(credential),
        },
    );
    assert_eq!(
        bindings
            .select(&request(recipient(&recipient_key().public_key())))
            .await
            .unwrap_err(),
        BindingError::Denied
    );
}
