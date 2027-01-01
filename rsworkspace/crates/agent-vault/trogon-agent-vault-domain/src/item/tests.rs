use trogon_decider::Evolve;
use trogon_decider_testing::TestCase;
use trogonai_agent_vault_proto::{VaultItemEventCase, v1alpha1};

use super::*;
use crate::domain::{
    CardEffect, CardExpiry, CardRejectionReason, DispatchId, ItemId, ItemKind, Label, LastFour, ProcessorTokenRef,
    ReplacementFailureReason, SecretRef, SecretVersion, SecretWriteFailure, UsageHint, Websites, WriteAbortReason,
};
use crate::test_support::*;

fn websites() -> Websites {
    Websites::parse(["login.example.com"]).unwrap()
}

fn add_login(item_id: &ItemId) -> AddLogin {
    AddLogin {
        evidence: admission(item_id, ItemKind::Login, None),
        profile_id: profile(),
        websites: websites(),
        usage_hint: None,
    }
}

fn card_token() -> ProcessorTokenRef {
    ProcessorTokenRef::parse("token-ref-1").unwrap()
}

fn tokenization() -> Tokenization {
    Tokenization::Tokenized {
        token_ref: card_token(),
        last_four: LastFour::parse("4242").unwrap(),
        expiry: CardExpiry::new(12, 2030).unwrap(),
    }
}

fn card_rejected(item_id: &ItemId, reason: CardRejectionReason) -> v1alpha1::VaultItemEvent {
    v1alpha1::VaultItemEvent {
        event: Some(
            v1alpha1::PaymentCardRejected {
                item_id: item_id.to_proto().into(),
                reason: reason.to_proto(),
            }
            .into(),
        ),
    }
}

// Reserving.

#[test]
fn owner_saves_a_login() {
    let id = item(1);
    TestCase::<AddLogin>::new()
        .given_no_history()
        .when(add_login(&id))
        .then([login_reserved(&id)]);
}

#[test]
fn a_login_carries_its_hint() {
    let id = item(1);
    let mut command = add_login(&id);
    command.usage_hint = Some(UsageHint::parse("use for the billing portal").unwrap());
    let (_, events) = trogon_decider_testing::evaluate_decision::<AddLogin>(ItemState::default(), &command).unwrap();
    let events = events.into_vec();
    let Some(VaultItemEventCase::LoginReserved(reserved)) = events[0].event.clone() else {
        panic!("expected LoginReserved");
    };
    assert_eq!(reserved.usage_hint.as_deref(), Some("use for the billing portal"));
}

#[test]
fn reject_a_login_with_no_website() {
    assert_eq!(
        Websites::parse(Vec::<String>::new()).unwrap_err(),
        crate::domain::WebsitesError::Empty
    );
}

#[test]
fn reject_adding_an_item_that_already_has_a_stream() {
    let id = item(1);
    TestCase::<AddLogin>::new()
        .given([login_reserved(&id)])
        .when(add_login(&id))
        .then_error(AddItemError::AlreadyReserved { item_id: id.clone() });
}

#[test]
fn reject_adding_an_item_as_a_kind_it_was_not_admitted_as() {
    let id = item(1);
    let mut command = add_login(&id);
    command.evidence = admission(&id, ItemKind::Contact, None);
    TestCase::<AddLogin>::new()
        .given_no_history()
        .when(command)
        .then_error(AddItemError::KindMismatch {
            item_id: id.clone(),
            admitted: "contact",
            requested: "login",
        });
}

#[test]
fn owner_saves_an_environment_secret() {
    let id = item(2);
    TestCase::<AddEnvironmentSecret>::new()
        .given_no_history()
        .when(AddEnvironmentSecret {
            evidence: admission(&id, ItemKind::EnvironmentSecret, Some("OPENAI_API_KEY")),
            label: None,
            usage_hint: None,
        })
        .then([env_reserved(&id, "OPENAI_API_KEY")]);
}

#[test]
fn an_environment_secret_keeps_its_label() {
    let id = item(2);
    let command = AddEnvironmentSecret {
        evidence: admission(&id, ItemKind::EnvironmentSecret, Some("OPENAI_API_KEY")),
        label: Some(Label::parse("OpenAI").unwrap()),
        usage_hint: None,
    };
    let (_, events) =
        trogon_decider_testing::evaluate_decision::<AddEnvironmentSecret>(ItemState::default(), &command).unwrap();
    let events = events.into_vec();
    let Some(VaultItemEventCase::EnvironmentSecretReserved(reserved)) = events[0].event.clone() else {
        panic!("expected EnvironmentSecretReserved");
    };
    assert_eq!(reserved.label.as_deref(), Some("OpenAI"));
}

#[test]
fn reject_an_environment_secret_admitted_as_a_login() {
    let id = item(2);
    TestCase::<AddEnvironmentSecret>::new()
        .given_no_history()
        .when(AddEnvironmentSecret {
            evidence: admission(&id, ItemKind::Login, None),
            label: None,
            usage_hint: None,
        })
        .then_error(AddItemError::KindMismatch {
            item_id: id,
            admitted: "login",
            requested: "environment_secret",
        });
}

#[test]
fn owner_starts_card_capture() {
    let id = item(3);
    TestCase::<AddPaymentCard>::new()
        .given_no_history()
        .when(AddPaymentCard {
            evidence: admission(&id, ItemKind::PaymentCard, None),
            profile_id: profile(),
            capture_ref: Some(crate::domain::CaptureRef::parse("capture-1").unwrap()),
            usage_hint: None,
        })
        .then([card_reserved(&id)]);
}

#[test]
fn a_contact_is_reserved_and_activated_in_one_decision() {
    let id = item(4);
    TestCase::<AddContact>::new()
        .given_no_history()
        .when(AddContact {
            evidence: admission(&id, ItemKind::Contact, None),
            profile_id: profile(),
            usage_hint: None,
        })
        .then([contact_reserved(&id), activated(&id)]);
}

// Writing the secret.

#[test]
fn secret_store_accepts_login_material() {
    let id = item(1);
    TestCase::<StoreVaultItemSecret>::new()
        .given([login_reserved(&id)])
        .when(StoreVaultItemSecret {
            item_id: id.clone(),
            write: SecretWrite::Stored {
                secret_ref: SecretRef::parse("secret-ref-1").unwrap(),
            },
        })
        .then([secret_stored(&id)]);
}

#[test]
fn secret_store_failure_aborts_the_write() {
    let id = item(2);
    TestCase::<StoreVaultItemSecret>::new()
        .given([env_reserved(&id, "OPENAI_API_KEY")])
        .when(StoreVaultItemSecret {
            item_id: id.clone(),
            write: SecretWrite::Failed(SecretWriteFailure::Unavailable),
        })
        .then([write_aborted(&id, WriteAbortReason::SecretStoreUnavailable)]);
    TestCase::<StoreVaultItemSecret>::new()
        .given([env_reserved(&id, "OPENAI_API_KEY")])
        .when(StoreVaultItemSecret {
            item_id: id.clone(),
            write: SecretWrite::Failed(SecretWriteFailure::Rejected),
        })
        .then([write_aborted(&id, WriteAbortReason::SecretStoreRejected)]);
}

#[test]
fn an_aborted_item_never_becomes_active() {
    let id = item(2);
    TestCase::<ActivateVaultItem>::new()
        .given([
            env_reserved(&id, "OPENAI_API_KEY"),
            write_aborted(&id, WriteAbortReason::SecretStoreUnavailable),
        ])
        .when(ActivateVaultItem { item_id: id.clone() })
        .then_error(ItemCommandError::WrongLifecycle {
            item_id: id.clone(),
            lifecycle: "write_aborted",
        });
}

fn store(id: &ItemId) -> StoreVaultItemSecret {
    StoreVaultItemSecret {
        item_id: id.clone(),
        write: SecretWrite::Stored {
            secret_ref: SecretRef::parse("secret-ref-1").unwrap(),
        },
    }
}

#[test]
fn reject_storing_a_secret_for_an_item_with_no_stream() {
    let id = item(1);
    TestCase::<StoreVaultItemSecret>::new()
        .given_no_history()
        .when(store(&id))
        .then_error(ItemCommandError::NotFound { item_id: id.clone() });
}

#[test]
fn reject_storing_a_secret_for_a_card_or_contact() {
    let id = item(3);
    TestCase::<StoreVaultItemSecret>::new()
        .given([card_reserved(&id)])
        .when(store(&id))
        .then_error(ItemCommandError::WrongKind {
            item_id: id.clone(),
            kind: "payment_card",
        });
}

#[test]
fn reject_storing_a_secret_twice() {
    let id = item(1);
    TestCase::<StoreVaultItemSecret>::new()
        .given([login_reserved(&id), secret_stored(&id)])
        .when(store(&id))
        .then_error(ItemCommandError::SecretAlreadyStored { item_id: id.clone() });
}

#[test]
fn reject_storing_a_secret_once_the_item_is_active() {
    let id = item(1);
    TestCase::<StoreVaultItemSecret>::new()
        .given(active_login(&id))
        .when(store(&id))
        .then_error(ItemCommandError::WrongLifecycle {
            item_id: id.clone(),
            lifecycle: "active",
        });
}

// Cards.

#[test]
fn processor_tokenizes_a_card() {
    let id = item(3);
    TestCase::<TokenizePaymentCard>::new()
        .given([card_reserved(&id)])
        .when(TokenizePaymentCard {
            item_id: id.clone(),
            tokenization: tokenization(),
        })
        .then([tokenized(&id)]);
}

#[test]
fn an_unavailable_processor_aborts_the_write() {
    let id = item(3);
    TestCase::<TokenizePaymentCard>::new()
        .given([card_reserved(&id)])
        .when(TokenizePaymentCard {
            item_id: id.clone(),
            tokenization: Tokenization::ProcessorUnavailable,
        })
        .then([write_aborted(&id, WriteAbortReason::CardProcessorUnavailable)]);
}

#[test]
fn reject_tokenizing_twice_or_a_non_card() {
    let id = item(3);
    TestCase::<TokenizePaymentCard>::new()
        .given([card_reserved(&id), tokenized(&id)])
        .when(TokenizePaymentCard {
            item_id: id.clone(),
            tokenization: tokenization(),
        })
        .then_error(ItemCommandError::CardOutOfOrder { item_id: id.clone() });
    let login = item(1);
    TestCase::<TokenizePaymentCard>::new()
        .given([login_reserved(&login)])
        .when(TokenizePaymentCard {
            item_id: login.clone(),
            tokenization: tokenization(),
        })
        .then_error(ItemCommandError::WrongKind {
            item_id: login.clone(),
            kind: "login",
        });
}

fn verify(id: &ItemId, verification: CardVerification) -> RecordPaymentCardVerification {
    RecordPaymentCardVerification {
        item_id: id.clone(),
        token_ref: card_token(),
        verification,
    }
}

#[test]
fn processor_verifies_a_card() {
    let id = item(3);
    TestCase::<RecordPaymentCardVerification>::new()
        .given([card_reserved(&id), tokenized(&id)])
        .when(verify(&id, CardVerification::Verified))
        .then([verified(&id)]);
}

#[test]
fn processor_rejects_a_card_and_the_write_is_aborted_in_the_same_decision() {
    let id = item(3);
    TestCase::<RecordPaymentCardVerification>::new()
        .given([card_reserved(&id), tokenized(&id)])
        .when(verify(&id, CardVerification::Rejected(CardRejectionReason::Inactive)))
        .then([
            card_rejected(&id, CardRejectionReason::Inactive),
            write_aborted(&id, WriteAbortReason::CardRejected),
        ]);
}

#[test]
fn reject_verifying_a_card_that_is_not_tokenized_or_with_another_token() {
    let id = item(3);
    TestCase::<RecordPaymentCardVerification>::new()
        .given([card_reserved(&id)])
        .when(verify(&id, CardVerification::Verified))
        .then_error(ItemCommandError::CardOutOfOrder { item_id: id.clone() });
    let mut command = verify(&id, CardVerification::Verified);
    command.token_ref = ProcessorTokenRef::parse("another-token").unwrap();
    TestCase::<RecordPaymentCardVerification>::new()
        .given([card_reserved(&id), tokenized(&id)])
        .when(command)
        .then_error(ItemCommandError::ForeignToken { item_id: id.clone() });
}

#[test]
fn reject_verifying_a_card_already_verified() {
    let id = item(3);
    TestCase::<RecordPaymentCardVerification>::new()
        .given([card_reserved(&id), tokenized(&id), verified(&id)])
        .when(verify(&id, CardVerification::Verified))
        .then_error(ItemCommandError::CardOutOfOrder { item_id: id.clone() });
}

// Activation.

#[test]
fn activate_a_stored_environment_secret() {
    let id = item(2);
    TestCase::<ActivateVaultItem>::new()
        .given([env_reserved(&id, "OPENAI_API_KEY"), secret_stored(&id)])
        .when(ActivateVaultItem { item_id: id.clone() })
        .then([activated(&id)]);
}

#[test]
fn activate_a_verified_card() {
    let id = item(3);
    TestCase::<ActivateVaultItem>::new()
        .given([card_reserved(&id), tokenized(&id), verified(&id)])
        .when(ActivateVaultItem { item_id: id.clone() })
        .then([activated(&id)]);
}

#[test]
fn reject_activation_of_an_unverified_card() {
    let id = item(3);
    TestCase::<ActivateVaultItem>::new()
        .given([card_reserved(&id)])
        .when(ActivateVaultItem { item_id: id.clone() })
        .then_error(ItemCommandError::CardNotVerified { item_id: id.clone() });
    TestCase::<ActivateVaultItem>::new()
        .given([card_reserved(&id), tokenized(&id)])
        .when(ActivateVaultItem { item_id: id.clone() })
        .then_error(ItemCommandError::CardNotVerified { item_id: id.clone() });
}

#[test]
fn reject_activation_of_a_login_with_no_stored_secret() {
    let id = item(1);
    TestCase::<ActivateVaultItem>::new()
        .given([login_reserved(&id)])
        .when(ActivateVaultItem { item_id: id.clone() })
        .then_error(ItemCommandError::SecretNotStored { item_id: id.clone() });
}

#[test]
fn reject_activating_an_active_item_or_a_missing_one() {
    let id = item(1);
    TestCase::<ActivateVaultItem>::new()
        .given(active_login(&id))
        .when(ActivateVaultItem { item_id: id.clone() })
        .then_error(ItemCommandError::WrongLifecycle {
            item_id: id.clone(),
            lifecycle: "active",
        });
    TestCase::<ActivateVaultItem>::new()
        .given_no_history()
        .when(ActivateVaultItem { item_id: id.clone() })
        .then_error(ItemCommandError::NotFound { item_id: id.clone() });
}

// Replacing and revising.

fn replace(id: &ItemId, version: u32) -> ReplaceVaultItemSecret {
    ReplaceVaultItemSecret {
        item_id: id.clone(),
        secret_ref: SecretRef::parse(format!("secret-ref-{version}")).unwrap(),
        version: SecretVersion::new(version).unwrap(),
    }
}

#[test]
fn owner_replaces_a_password() {
    let id = item(1);
    TestCase::<ReplaceVaultItemSecret>::new()
        .given(active_login(&id))
        .when(replace(&id, 2))
        .then([secret_replaced(&id, 2)]);
    TestCase::<ReplaceVaultItemSecret>::new()
        .given(active_login(&id))
        .given([secret_replaced(&id, 2)])
        .when(replace(&id, 3))
        .then([secret_replaced(&id, 3)]);
}

#[test]
fn reject_a_replacement_that_skips_or_repeats_a_version() {
    let id = item(1);
    for version in [1, 3] {
        TestCase::<ReplaceVaultItemSecret>::new()
            .given(active_login(&id))
            .when(replace(&id, version))
            .then_error(ItemCommandError::SecretVersionOutOfOrder {
                item_id: id.clone(),
                expected: 2,
            });
    }
}

#[test]
fn reject_replacing_the_secret_of_a_contact_card_or_inactive_item() {
    let contact = item(4);
    TestCase::<ReplaceVaultItemSecret>::new()
        .given(active_contact(&contact))
        .when(replace(&contact, 2))
        .then_error(ItemCommandError::WrongKind {
            item_id: contact.clone(),
            kind: "contact",
        });
    let id = item(1);
    TestCase::<ReplaceVaultItemSecret>::new()
        .given([login_reserved(&id), secret_stored(&id)])
        .when(replace(&id, 2))
        .then_error(ItemCommandError::WrongLifecycle {
            item_id: id.clone(),
            lifecycle: "reserved",
        });
}

#[test]
fn owner_tells_the_bot_when_to_use_an_item() {
    let id = item(1);
    let hint = UsageHint::parse("use for the billing portal").unwrap();
    TestCase::<ReviseVaultItemHint>::new()
        .given(active_login(&id))
        .when(ReviseVaultItemHint {
            item_id: id.clone(),
            usage_hint: Some(hint),
        })
        .then([v1alpha1::VaultItemEvent {
            event: Some(
                v1alpha1::VaultItemHintRevised {
                    item_id: id.to_proto().into(),
                    usage_hint: Some("use for the billing portal".to_string()),
                }
                .into(),
            ),
        }]);
}

#[test]
fn a_hint_can_be_cleared_on_a_disabled_item_but_not_a_reserved_one() {
    let id = item(1);
    let cleared = v1alpha1::VaultItemEvent {
        event: Some(
            v1alpha1::VaultItemHintRevised {
                item_id: id.to_proto().into(),
                usage_hint: None,
            }
            .into(),
        ),
    };
    TestCase::<ReviseVaultItemHint>::new()
        .given(active_login(&id))
        .given([disabled(&id)])
        .when(ReviseVaultItemHint {
            item_id: id.clone(),
            usage_hint: None,
        })
        .then([cleared]);
    TestCase::<ReviseVaultItemHint>::new()
        .given([login_reserved(&id)])
        .when(ReviseVaultItemHint {
            item_id: id.clone(),
            usage_hint: None,
        })
        .then_error(ItemCommandError::WrongLifecycle {
            item_id: id.clone(),
            lifecycle: "reserved",
        });
}

// Disable, enable, destroy.

#[test]
fn owner_disables_and_re_enables_an_item() {
    let id = item(1);
    TestCase::<DisableVaultItem>::new()
        .given(active_login(&id))
        .when(DisableVaultItem { item_id: id.clone() })
        .then([disabled(&id)]);
    let enabled = v1alpha1::VaultItemEvent {
        event: Some(
            v1alpha1::VaultItemEnabled {
                item_id: id.to_proto().into(),
            }
            .into(),
        ),
    };
    TestCase::<EnableVaultItem>::new()
        .given(active_login(&id))
        .given([disabled(&id)])
        .when(EnableVaultItem { item_id: id.clone() })
        .then([enabled]);
}

#[test]
fn reject_disabling_a_disabled_item_and_enabling_an_active_one() {
    let id = item(1);
    TestCase::<DisableVaultItem>::new()
        .given(active_login(&id))
        .given([disabled(&id)])
        .when(DisableVaultItem { item_id: id.clone() })
        .then_error(ItemCommandError::WrongLifecycle {
            item_id: id.clone(),
            lifecycle: "disabled",
        });
    TestCase::<EnableVaultItem>::new()
        .given(active_login(&id))
        .when(EnableVaultItem { item_id: id.clone() })
        .then_error(ItemCommandError::WrongLifecycle {
            item_id: id.clone(),
            lifecycle: "active",
        });
}

#[test]
fn owner_destroys_a_disabled_item_and_the_store_completes_it() {
    let id = item(1);
    TestCase::<DestroyVaultItem>::new()
        .given(active_login(&id))
        .given([disabled(&id)])
        .when(DestroyVaultItem { item_id: id.clone() })
        .then([destruction_scheduled(&id)]);
    TestCase::<CompleteVaultItemDestruction>::new()
        .given(active_login(&id))
        .given([disabled(&id), destruction_scheduled(&id)])
        .when(CompleteVaultItemDestruction { item_id: id.clone() })
        .then([destroyed(&id)]);
}

#[test]
fn an_item_whose_write_was_abandoned_can_be_destroyed() {
    let id = item(2);
    TestCase::<DestroyVaultItem>::new()
        .given([
            env_reserved(&id, "OPENAI_API_KEY"),
            write_aborted(&id, WriteAbortReason::SecretStoreUnavailable),
        ])
        .when(DestroyVaultItem { item_id: id.clone() })
        .then([destruction_scheduled(&id)]);
}

#[test]
fn reject_destroy_of_an_active_item() {
    let id = item(1);
    TestCase::<DestroyVaultItem>::new()
        .given(active_login(&id))
        .when(DestroyVaultItem { item_id: id.clone() })
        .then_error(ItemCommandError::WrongLifecycle {
            item_id: id.clone(),
            lifecycle: "active",
        });
}

#[test]
fn reject_completing_a_destruction_that_was_not_scheduled() {
    let id = item(1);
    TestCase::<CompleteVaultItemDestruction>::new()
        .given(active_login(&id))
        .given([disabled(&id)])
        .when(CompleteVaultItemDestruction { item_id: id.clone() })
        .then_error(ItemCommandError::WrongLifecycle {
            item_id: id.clone(),
            lifecycle: "disabled",
        });
}

#[test]
fn a_destroyed_item_cannot_move_again() {
    let id = item(1);
    let history: Vec<_> = active_login(&id)
        .into_iter()
        .chain([disabled(&id), destruction_scheduled(&id), destroyed(&id)])
        .collect();
    TestCase::<EnableVaultItem>::new()
        .given(history)
        .when(EnableVaultItem { item_id: id.clone() })
        .then_terminal(VaultItemOutcome::Destroyed);
}

#[test]
fn destruction_clears_the_references() {
    let id = item(1);
    let state =
        item_with(
            active_login(&id)
                .into_iter()
                .chain([disabled(&id), destruction_scheduled(&id), destroyed(&id)]),
        );
    assert_eq!(state.lifecycle(), Some(ItemLifecycle::Destroyed));
    assert_eq!(
        trogon_decider_testing::terminal_outcome(&state),
        Some(VaultItemOutcome::Destroyed)
    );
    assert!(!state.secret_stored());
    assert!(state.secret_ref.is_none());
}

#[test]
fn every_rejection_has_a_stable_reason_code() {
    let id = item(1);
    let codes = [
        (
            ItemCommandError::NotFound { item_id: id.clone() }.reason_code(),
            "ITEM_NOT_FOUND",
        ),
        (
            ItemCommandError::WrongLifecycle {
                item_id: id.clone(),
                lifecycle: "x",
            }
            .reason_code(),
            "ITEM_WRONG_LIFECYCLE",
        ),
        (
            ItemCommandError::WrongKind {
                item_id: id.clone(),
                kind: "x",
            }
            .reason_code(),
            "ITEM_WRONG_KIND",
        ),
        (
            ItemCommandError::SecretAlreadyStored { item_id: id.clone() }.reason_code(),
            "SECRET_ALREADY_STORED",
        ),
        (
            ItemCommandError::SecretNotStored { item_id: id.clone() }.reason_code(),
            "SECRET_NOT_STORED",
        ),
        (
            ItemCommandError::CardNotVerified { item_id: id.clone() }.reason_code(),
            "CARD_NOT_VERIFIED",
        ),
        (
            ItemCommandError::CardOutOfOrder { item_id: id.clone() }.reason_code(),
            "CARD_OUT_OF_ORDER",
        ),
        (
            ItemCommandError::ForeignToken { item_id: id.clone() }.reason_code(),
            "CARD_FOREIGN_TOKEN",
        ),
        (
            ItemCommandError::SecretVersionOutOfOrder {
                item_id: id.clone(),
                expected: 2,
            }
            .reason_code(),
            "SECRET_VERSION_OUT_OF_ORDER",
        ),
        (
            ItemCommandError::ReplacementPending { item_id: id.clone() }.reason_code(),
            "CARD_REPLACEMENT_PENDING",
        ),
        (
            ItemCommandError::NoReplacementDue { item_id: id.clone() }.reason_code(),
            "CARD_REPLACEMENT_NOT_DUE",
        ),
        (
            AddItemError::AlreadyReserved { item_id: id.clone() }.reason_code(),
            "ITEM_ALREADY_EXISTS",
        ),
        (
            AddItemError::KindMismatch {
                item_id: id.clone(),
                admitted: "a",
                requested: "b",
            }
            .reason_code(),
            "ITEM_KIND_MISMATCH",
        ),
    ];
    for (actual, expected) in codes {
        assert_eq!(actual, expected);
    }
}

// Evolve.

fn replay(events: impl IntoIterator<Item = v1alpha1::VaultItemEvent>) -> Result<ItemState, EvolveError> {
    events
        .into_iter()
        .try_fold(ItemState::default(), |state, event| state.evolve(&event))
}

#[test]
fn evolve_follows_the_card_path() {
    let id = item(3);
    let state = replay([card_reserved(&id), tokenized(&id)]).unwrap();
    assert_eq!(state.card_stage(), Some(CardStage::Tokenized));
    assert!(state.holds_token(&card_token()));
    assert_eq!(state.last_four.as_deref(), Some("4242"));
    let state = replay([card_reserved(&id), tokenized(&id), verified(&id), activated(&id)]).unwrap();
    assert_eq!(state.card_stage(), Some(CardStage::Verified));
    assert!(state.is_active());
    let state = replay([
        card_reserved(&id),
        tokenized(&id),
        card_rejected(&id, CardRejectionReason::Declined),
        write_aborted(&id, WriteAbortReason::CardRejected),
    ])
    .unwrap();
    assert_eq!(state.card_stage(), Some(CardStage::Rejected));
    assert_eq!(state.lifecycle(), Some(ItemLifecycle::WriteAborted));
}

#[test]
fn evolve_tracks_secret_versions_and_hints() {
    let id = item(1);
    let state = replay(active_login(&id).into_iter().chain([secret_replaced(&id, 2)])).unwrap();
    assert_eq!(state.secret_version().map(SecretVersion::get), Some(2));
    assert_eq!(state.kind(), Some(ItemKind::Login));
    assert_eq!(state.item_id(), Some(id.clone()));
    assert_eq!(state.vault_id(), Some(vault()));
    assert_eq!(state.project_id(), Some(project()));
    assert_eq!(state.usage_hint(), None);
}

#[test]
fn evolve_rejects_impossible_histories() {
    let id = item(1);
    let other = item(2);
    assert_eq!(
        replay([v1alpha1::VaultItemEvent::default()]).unwrap_err(),
        EvolveError::MissingEvent
    );
    assert_eq!(
        replay([login_reserved(&id), login_reserved(&id)]).unwrap_err(),
        EvolveError::AlreadyReserved
    );
    assert_eq!(replay([activated(&id)]).unwrap_err(), EvolveError::NotReserved);
    assert_eq!(
        replay([login_reserved(&id), activated(&other)]).unwrap_err(),
        EvolveError::ForeignItem
    );
    assert_eq!(
        replay([login_reserved(&id), secret_stored(&id), secret_stored(&id)]).unwrap_err(),
        EvolveError::SecretAlreadyStored
    );
    assert_eq!(
        replay([contact_reserved(&id), secret_stored(&id)]).unwrap_err(),
        EvolveError::WrongKind { kind: "contact" }
    );
    assert_eq!(
        replay(active_login(&id).into_iter().chain([secret_replaced(&id, 3)])).unwrap_err(),
        EvolveError::SecretVersionOutOfOrder
    );
    assert_eq!(
        replay([login_reserved(&id), enabled_event(&id)]).unwrap_err(),
        EvolveError::WrongLifecycle { lifecycle: "reserved" }
    );
    assert_eq!(
        replay([card_reserved(&id), verified(&id)]).unwrap_err(),
        EvolveError::CardOutOfOrder
    );
    let other_token = v1alpha1::VaultItemEvent {
        event: Some(
            v1alpha1::PaymentCardVerified {
                item_id: id.to_proto().into(),
                processor_token_ref: "someone-else".to_string(),
            }
            .into(),
        ),
    };
    assert_eq!(
        replay([card_reserved(&id), tokenized(&id), other_token]).unwrap_err(),
        EvolveError::ForeignToken
    );
}

fn enabled_event(id: &ItemId) -> v1alpha1::VaultItemEvent {
    v1alpha1::VaultItemEvent {
        event: Some(
            v1alpha1::VaultItemEnabled {
                item_id: id.to_proto().into(),
            }
            .into(),
        ),
    }
}

#[test]
fn evolve_reports_a_missing_field() {
    let missing = v1alpha1::VaultItemEvent {
        event: Some(v1alpha1::LoginReserved::default().into()),
    };
    assert_eq!(replay([missing]).unwrap_err(), EvolveError::MissingField("item_id"));
}

#[test]
fn event_item_id_routes_every_event_to_its_item() {
    let id = item(1);
    let object_id = id.to_string();
    assert_eq!(
        event_item_id(&login_reserved(&id)).map(|i| i.value.as_str()),
        Some(object_id.as_str())
    );
    assert_eq!(
        event_item_id(&destroyed(&id)).map(|i| i.value.as_str()),
        Some(object_id.as_str())
    );
    assert!(event_item_id(&v1alpha1::VaultItemEvent::default()).is_none());
}

#[test]
fn lifecycle_names_are_stable() {
    assert_eq!(ItemLifecycle::DestructionScheduled.as_str(), "destruction_scheduled");
    assert_eq!(ItemLifecycle::Destroyed.as_str(), "destroyed");
}

// Claims.

fn claim_effect(id: &ItemId, effect: CardEffect, dispatch: &str, claims_seen: u32) -> ClaimPaymentCardEffect {
    ClaimPaymentCardEffect {
        item_id: id.clone(),
        effect,
        dispatch_id: DispatchId::parse(dispatch).unwrap(),
        claims_seen,
    }
}

#[test]
fn a_processor_claims_each_card_call_when_it_is_due() {
    let id = item(3);
    TestCase::<ClaimPaymentCardEffect>::new()
        .given([card_reserved(&id)])
        .when(claim_effect(&id, CardEffect::Tokenize, "worker-a", 0))
        .then([effect_dispatched(&id, CardEffect::Tokenize, "worker-a", 1)]);
    TestCase::<ClaimPaymentCardEffect>::new()
        .given([card_reserved(&id), tokenized(&id)])
        .when(claim_effect(&id, CardEffect::Verify, "worker-a", 0))
        .then([effect_dispatched(&id, CardEffect::Verify, "worker-a", 1)]);
    let mut destroying = active_card(&id);
    destroying.extend([disabled(&id), destruction_scheduled(&id)]);
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(destroying)
        .when(claim_effect(&id, CardEffect::Forget, "worker-a", 0))
        .then([effect_dispatched(&id, CardEffect::Forget, "worker-a", 1)]);
}

#[test]
fn a_second_claim_of_the_same_call_is_refused_unless_it_saw_the_first() {
    let id = item(3);
    let history = [
        card_reserved(&id),
        effect_dispatched(&id, CardEffect::Tokenize, "worker-a", 1),
    ];
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(history.clone())
        .when(claim_effect(&id, CardEffect::Tokenize, "worker-b", 0))
        .then_error(ItemCommandError::EffectClaimMoved {
            item_id: id.clone(),
            effect: "tokenize",
            expected: 0,
            actual: 1,
        });
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(history)
        .when(claim_effect(&id, CardEffect::Tokenize, "worker-b", 1))
        .then([effect_dispatched(&id, CardEffect::Tokenize, "worker-b", 2)]);
}

#[test]
fn the_claim_count_restarts_for_the_next_call() {
    let id = item(3);
    let state = item_with([
        card_reserved(&id),
        effect_dispatched(&id, CardEffect::Tokenize, "worker-a", 1),
        tokenized(&id),
    ]);
    assert_eq!(state.claims_of(CardEffect::Tokenize), 1);
    assert_eq!(state.claims_of(CardEffect::Verify), 0);
    TestCase::<ClaimPaymentCardEffect>::new()
        .given([
            card_reserved(&id),
            effect_dispatched(&id, CardEffect::Tokenize, "worker-a", 1),
            tokenized(&id),
        ])
        .when(claim_effect(&id, CardEffect::Verify, "worker-a", 0))
        .then([effect_dispatched(&id, CardEffect::Verify, "worker-a", 1)]);
}

#[test]
fn reject_claiming_a_call_that_is_not_due() {
    let id = item(3);
    let not_due = |effect: CardEffect| ItemCommandError::EffectNotDue {
        item_id: id.clone(),
        effect: effect.as_str(),
    };
    TestCase::<ClaimPaymentCardEffect>::new()
        .given([card_reserved(&id), tokenized(&id)])
        .when(claim_effect(&id, CardEffect::Tokenize, "w", 0))
        .then_error(not_due(CardEffect::Tokenize));
    TestCase::<ClaimPaymentCardEffect>::new()
        .given([card_reserved(&id)])
        .when(claim_effect(&id, CardEffect::Verify, "w", 0))
        .then_error(not_due(CardEffect::Verify));
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(active_card(&id))
        .when(claim_effect(&id, CardEffect::Forget, "w", 0))
        .then_error(not_due(CardEffect::Forget));
    let login = item(1);
    TestCase::<ClaimPaymentCardEffect>::new()
        .given([login_reserved(&login)])
        .when(claim_effect(&login, CardEffect::Tokenize, "w", 0))
        .then_error(ItemCommandError::EffectNotDue {
            item_id: login.clone(),
            effect: "tokenize",
        });
    TestCase::<ClaimPaymentCardEffect>::new()
        .given_no_history()
        .when(claim_effect(&id, CardEffect::Tokenize, "w", 0))
        .then_error(ItemCommandError::NotFound { item_id: id.clone() });
}

#[test]
fn evolve_refuses_a_claim_that_is_not_due_or_out_of_order() {
    let id = item(3);
    let reserved = item_with([card_reserved(&id)]);
    assert_eq!(
        reserved
            .clone()
            .evolve(&effect_dispatched(&id, CardEffect::Tokenize, "w", 2))
            .unwrap_err(),
        EvolveError::ClaimOutOfOrder
    );
    assert_eq!(
        reserved
            .evolve(&effect_dispatched(&id, CardEffect::Forget, "w", 1))
            .unwrap_err(),
        EvolveError::ClaimOutOfOrder
    );
}

// Card replacement.

fn new_card_token() -> ProcessorTokenRef {
    ProcessorTokenRef::parse("token-ref-2").unwrap()
}

fn replacement_tokenization() -> ReplacementTokenization {
    ReplacementTokenization::Tokenized {
        token_ref: new_card_token(),
        last_four: LastFour::parse("1111").unwrap(),
        expiry: CardExpiry::new(1, 2031).unwrap(),
    }
}

fn replace_card(id: &ItemId, capture: &str) -> ReplacePaymentCard {
    ReplacePaymentCard {
        item_id: id.clone(),
        capture_ref: crate::domain::CaptureRef::parse(capture).unwrap(),
    }
}

fn requested_card(id: &ItemId) -> Vec<v1alpha1::VaultItemEvent> {
    let mut history = active_card(id);
    history.push(replacement_requested(id, "capture-2", 1));
    history
}

#[test]
fn owner_replaces_the_card_in_use() {
    let id = item(3);
    TestCase::<ReplacePaymentCard>::new()
        .given(active_card(&id))
        .when(replace_card(&id, "capture-2"))
        .then([replacement_requested(&id, "capture-2", 1)]);
}

#[test]
fn a_second_replacement_is_numbered_after_the_first() {
    let id = item(3);
    let mut history = requested_card(&id);
    history.extend([
        replacement_tokenized(&id, "token-ref-2", 1),
        replacement_verified(&id, "token-ref-2", 1),
        replacement_completed(&id, 1),
    ]);
    TestCase::<ReplacePaymentCard>::new()
        .given(history)
        .when(replace_card(&id, "capture-3"))
        .then([replacement_requested(&id, "capture-3", 2)]);
}

#[test]
fn reject_replacing_a_card_that_is_not_active() {
    let id = item(3);
    let wrong = |lifecycle: &'static str| ItemCommandError::WrongLifecycle {
        item_id: id.clone(),
        lifecycle,
    };
    let mut removed = active_card(&id);
    removed.extend([disabled(&id), destruction_scheduled(&id), destroyed(&id)]);
    TestCase::<ReplacePaymentCard>::new()
        .given(removed)
        .when(replace_card(&id, "capture-2"))
        .then_terminal(VaultItemOutcome::Destroyed);
    let mut disabled_card = active_card(&id);
    disabled_card.push(disabled(&id));
    TestCase::<ReplacePaymentCard>::new()
        .given(disabled_card)
        .when(replace_card(&id, "capture-2"))
        .then_error(wrong("disabled"));
    TestCase::<ReplacePaymentCard>::new()
        .given_no_history()
        .when(replace_card(&id, "capture-2"))
        .then_error(ItemCommandError::NotFound { item_id: id.clone() });
}

#[test]
fn reject_replacing_something_that_is_not_a_card() {
    let login = item(1);
    TestCase::<ReplacePaymentCard>::new()
        .given(active_login(&login))
        .when(replace_card(&login, "capture-2"))
        .then_error(ItemCommandError::WrongKind {
            item_id: login.clone(),
            kind: "login",
        });
}

#[test]
fn reject_a_replacement_while_one_is_pending() {
    let id = item(3);
    let pending = ItemCommandError::ReplacementPending { item_id: id.clone() };
    TestCase::<ReplacePaymentCard>::new()
        .given(requested_card(&id))
        .when(replace_card(&id, "capture-3"))
        .then_error(pending.clone());
    let mut awaiting_approval = requested_card(&id);
    awaiting_approval.push(replacement_tokenized(&id, "token-ref-2", 1));
    TestCase::<ReplacePaymentCard>::new()
        .given(awaiting_approval.clone())
        .when(replace_card(&id, "capture-3"))
        .then_error(pending.clone());
    let mut forgetting = awaiting_approval;
    forgetting.push(replacement_verified(&id, "token-ref-2", 1));
    TestCase::<ReplacePaymentCard>::new()
        .given(forgetting)
        .when(replace_card(&id, "capture-3"))
        .then_error(pending);
}

#[test]
fn the_processor_records_the_new_token() {
    let id = item(3);
    TestCase::<TokenizeReplacementCard>::new()
        .given(requested_card(&id))
        .when(TokenizeReplacementCard {
            item_id: id.clone(),
            tokenization: replacement_tokenization(),
        })
        .then([replacement_tokenized(&id, "token-ref-2", 1)]);
    TestCase::<TokenizeReplacementCard>::new()
        .given(requested_card(&id))
        .when(TokenizeReplacementCard {
            item_id: id.clone(),
            tokenization: ReplacementTokenization::Refused,
        })
        .then([replacement_failed(&id, 1, ReplacementFailureReason::CaptureRefused)]);
}

#[test]
fn reject_a_replacement_answer_nobody_asked_for() {
    let id = item(3);
    TestCase::<TokenizeReplacementCard>::new()
        .given(active_card(&id))
        .when(TokenizeReplacementCard {
            item_id: id.clone(),
            tokenization: replacement_tokenization(),
        })
        .then_error(ItemCommandError::NoReplacementDue { item_id: id.clone() });
    TestCase::<CompleteCardReplacement>::new()
        .given(requested_card(&id))
        .when(CompleteCardReplacement { item_id: id.clone() })
        .then_error(ItemCommandError::NoReplacementDue { item_id: id.clone() });
    // A token the processor has not approved cannot be verified before it exists.
    TestCase::<VerifyReplacementCard>::new()
        .given(requested_card(&id))
        .when(VerifyReplacementCard {
            item_id: id.clone(),
            verification: ReplacementVerification::Approved,
        })
        .then_error(ItemCommandError::NoReplacementDue { item_id: id.clone() });
}

fn awaiting_approval(id: &ItemId) -> Vec<v1alpha1::VaultItemEvent> {
    let mut history = requested_card(id);
    history.push(replacement_tokenized(id, "token-ref-2", 1));
    history
}

#[test]
fn an_approved_replacement_token_becomes_the_card_in_use() {
    let id = item(3);
    TestCase::<VerifyReplacementCard>::new()
        .given(awaiting_approval(&id))
        .when(VerifyReplacementCard {
            item_id: id.clone(),
            verification: ReplacementVerification::Approved,
        })
        .then([replacement_verified(&id, "token-ref-2", 1)]);
}

#[test]
fn a_declined_replacement_token_records_a_typed_failure() {
    let id = item(3);
    for (rejection, reason) in [
        (CardRejectionReason::Declined, ReplacementFailureReason::CardDeclined),
        (CardRejectionReason::Inactive, ReplacementFailureReason::CardInactive),
        (CardRejectionReason::Expired, ReplacementFailureReason::CardExpired),
        (
            CardRejectionReason::UnsupportedCard,
            ReplacementFailureReason::CardUnsupported,
        ),
    ] {
        TestCase::<VerifyReplacementCard>::new()
            .given(awaiting_approval(&id))
            .when(VerifyReplacementCard {
                item_id: id.clone(),
                verification: ReplacementVerification::Rejected(rejection),
            })
            .then([replacement_failed(&id, 1, reason)]);
    }
}

#[test]
fn forgetting_the_displaced_token_completes_the_replacement() {
    let id = item(3);
    let mut history = requested_card(&id);
    history.push(replacement_tokenized(&id, "token-ref-2", 1));
    history.push(replacement_verified(&id, "token-ref-2", 1));
    TestCase::<CompleteCardReplacement>::new()
        .given(history)
        .when(CompleteCardReplacement { item_id: id.clone() })
        .then([replacement_completed(&id, 1)]);
}

#[test]
fn the_replacement_follows_its_events_through_state() {
    let id = item(3);
    let requested = item_with(requested_card(&id));
    assert!(requested.replacement_pending());
    assert_eq!(requested.replacement_number(), 1);
    assert!(requested.holds_token(&card_token()));

    // Tokenized: the new token is held, the card in use does not change.
    let tokenized_state = item_with(awaiting_approval(&id));
    assert!(tokenized_state.holds_token(&card_token()));
    assert_eq!(tokenized_state.replacement_token_ref(), Some(new_card_token()));
    assert_eq!(tokenized_state.replaced_token_ref(), None);
    assert!(tokenized_state.replacement_pending());
    assert!(tokenized_state.effect_due(CardEffect::ReplaceVerify));
    assert!(!tokenized_state.effect_due(CardEffect::ReplaceForget));

    // Verified: the new token is in use and the old one awaits being forgotten.
    let mut history = awaiting_approval(&id);
    history.push(replacement_verified(&id, "token-ref-2", 1));
    let verified = item_with(history.clone());
    assert!(verified.holds_token(&new_card_token()));
    assert_eq!(verified.replaced_token_ref(), Some(card_token()));
    assert_eq!(verified.replacement_token_ref(), None);
    assert_eq!(verified.last_four.as_deref(), Some("1111"));
    assert_eq!((verified.expiry.month, verified.expiry.year), (1, 2031));
    assert!(verified.effect_due(CardEffect::ReplaceForget));
    assert!(!verified.effect_due(CardEffect::ReplaceVerify));

    history.push(replacement_completed(&id, 1));
    let done = item_with(history);
    assert!(!done.replacement_pending());
    assert_eq!(done.replaced_token_ref(), None);
    assert!(done.holds_token(&new_card_token()));
}

#[test]
fn a_refused_replacement_leaves_the_card_in_use() {
    let id = item(3);
    let mut history = requested_card(&id);
    history.push(replacement_failed(&id, 1, ReplacementFailureReason::CaptureRefused));
    let state = item_with(history);
    assert!(!state.replacement_pending());
    assert!(state.holds_token(&card_token()));
    assert_eq!(state.replaced_token_ref(), None);
    assert_eq!(
        state.last_replacement_failure(),
        Some(ReplacementFailureReason::CaptureRefused)
    );
}

#[test]
fn a_declined_replacement_keeps_the_old_card_and_forgets_the_declined_token() {
    let id = item(3);
    let mut history = awaiting_approval(&id);
    history.push(replacement_failed(&id, 1, ReplacementFailureReason::CardDeclined));
    let state = item_with(history.clone());
    assert!(state.holds_token(&card_token()), "the old card stays the card in use");
    assert_eq!(state.last_four.as_deref(), Some("4242"));
    assert_eq!(state.replacement_token_ref(), None);
    assert_eq!(state.replaced_token_ref(), Some(new_card_token()));
    assert!(
        state.replacement_pending(),
        "the declined token still has to be forgotten"
    );
    assert!(state.effect_due(CardEffect::ReplaceForget));
    assert_eq!(
        state.last_replacement_failure(),
        Some(ReplacementFailureReason::CardDeclined)
    );

    TestCase::<CompleteCardReplacement>::new()
        .given(history.clone())
        .when(CompleteCardReplacement { item_id: id.clone() })
        .then([replacement_completed(&id, 1)]);
    history.push(replacement_completed(&id, 1));
    let done = item_with(history.clone());
    assert!(!done.replacement_pending());
    assert!(done.holds_token(&card_token()));
    assert_eq!(
        done.last_replacement_failure(),
        Some(ReplacementFailureReason::CardDeclined),
        "the outcome stays visible until the next replacement starts"
    );

    history.push(replacement_requested(&id, "capture-3", 2));
    assert_eq!(item_with(history).last_replacement_failure(), None);
}

#[test]
fn an_approved_replacement_clears_an_earlier_failure() {
    let id = item(3);
    let mut history = requested_card(&id);
    history.extend([
        replacement_failed(&id, 1, ReplacementFailureReason::CaptureRefused),
        replacement_requested(&id, "capture-3", 2),
        replacement_tokenized(&id, "token-ref-2", 2),
        replacement_verified(&id, "token-ref-2", 2),
    ]);
    let state = item_with(history);
    assert_eq!(state.last_replacement_failure(), None);
    assert!(state.holds_token(&new_card_token()));
}

#[test]
fn a_capture_that_yields_the_same_token_displaces_nothing() {
    let id = item(3);
    let mut history = requested_card(&id);
    history.extend([
        replacement_tokenized(&id, "token-ref-1", 1),
        replacement_verified(&id, "token-ref-1", 1),
    ]);
    let state = item_with(history);
    assert_eq!(state.replaced_token_ref(), None);
    assert!(state.holds_token(&card_token()));
    assert!(!state.replacement_pending());
}

#[test]
fn a_declined_token_equal_to_the_card_in_use_is_not_forgotten() {
    let id = item(3);
    let mut history = requested_card(&id);
    history.extend([
        replacement_tokenized(&id, "token-ref-1", 1),
        replacement_failed(&id, 1, ReplacementFailureReason::CardDeclined),
    ]);
    let state = item_with(history);
    assert_eq!(state.replaced_token_ref(), None);
    assert!(state.holds_token(&card_token()));
}

#[test]
fn a_replacement_claim_retried_after_a_timeout_reuses_its_idempotency_key() {
    let id = item(3);
    let key = |state: &ItemState| {
        crate::domain::IdempotencyKey::for_card_replacement(
            &id,
            CardEffect::ReplaceTokenize,
            state.replacement_number(),
        )
    };
    let first = item_with(requested_card(&id));
    let mut history = requested_card(&id);
    history.push(effect_dispatched(&id, CardEffect::ReplaceTokenize, "worker-a", 1));
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(requested_card(&id))
        .when(claim_effect(&id, CardEffect::ReplaceTokenize, "worker-a", 0))
        .then([effect_dispatched(&id, CardEffect::ReplaceTokenize, "worker-a", 1)]);
    // The takeover is a second claim that saw the first.
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(history.clone())
        .when(claim_effect(&id, CardEffect::ReplaceTokenize, "worker-b", 1))
        .then([effect_dispatched(&id, CardEffect::ReplaceTokenize, "worker-b", 2)]);
    let retried = item_with({
        history.push(effect_dispatched(&id, CardEffect::ReplaceTokenize, "worker-b", 2));
        history
    });
    assert_eq!(key(&first), key(&retried));
    assert_eq!(
        key(&retried).as_str(),
        format!("agent-vault:item:{id}:replacement:1:replace_tokenize")
    );
}

#[test]
fn the_next_replacement_gets_a_new_idempotency_key_and_fresh_claims() {
    let id = item(3);
    let mut history = requested_card(&id);
    history.extend([
        effect_dispatched(&id, CardEffect::ReplaceTokenize, "worker-a", 1),
        replacement_tokenized(&id, "token-ref-2", 1),
        effect_dispatched(&id, CardEffect::ReplaceVerify, "worker-a", 1),
        replacement_verified(&id, "token-ref-2", 1),
        effect_dispatched(&id, CardEffect::ReplaceForget, "worker-a", 1),
        replacement_completed(&id, 1),
        replacement_requested(&id, "capture-3", 2),
    ]);
    let state = item_with(history.clone());
    assert_eq!(state.replacement_number(), 2);
    assert_eq!(state.claims_of(CardEffect::ReplaceTokenize), 0);
    assert_eq!(state.claims_of(CardEffect::ReplaceVerify), 0);
    assert_eq!(
        crate::domain::IdempotencyKey::for_card_replacement(&id, CardEffect::ReplaceVerify, 2).as_str(),
        format!("agent-vault:item:{id}:replacement:2:replace_verify")
    );
    assert_ne!(
        crate::domain::IdempotencyKey::for_card_replacement(&id, CardEffect::ReplaceTokenize, 1),
        crate::domain::IdempotencyKey::for_card_replacement(&id, CardEffect::ReplaceTokenize, 2)
    );
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(history)
        .when(claim_effect(&id, CardEffect::ReplaceTokenize, "worker-a", 0))
        .then([effect_dispatched(&id, CardEffect::ReplaceTokenize, "worker-a", 1)]);
}

#[test]
fn reject_claiming_replacement_calls_that_are_not_due() {
    let id = item(3);
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(active_card(&id))
        .when(claim_effect(&id, CardEffect::ReplaceTokenize, "w", 0))
        .then_error(ItemCommandError::EffectNotDue {
            item_id: id.clone(),
            effect: "replace_tokenize",
        });
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(requested_card(&id))
        .when(claim_effect(&id, CardEffect::ReplaceVerify, "w", 0))
        .then_error(ItemCommandError::EffectNotDue {
            item_id: id.clone(),
            effect: "replace_verify",
        });
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(awaiting_approval(&id))
        .when(claim_effect(&id, CardEffect::ReplaceForget, "w", 0))
        .then_error(ItemCommandError::EffectNotDue {
            item_id: id.clone(),
            effect: "replace_forget",
        });
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(awaiting_approval(&id))
        .when(claim_effect(&id, CardEffect::ReplaceVerify, "w", 0))
        .then([effect_dispatched(&id, CardEffect::ReplaceVerify, "w", 1)]);
    TestCase::<ClaimPaymentCardEffect>::new()
        .given(requested_card(&id))
        .when(claim_effect(&id, CardEffect::ReplaceForget, "w", 0))
        .then_error(ItemCommandError::EffectNotDue {
            item_id: id.clone(),
            effect: "replace_forget",
        });
}

#[test]
fn destruction_waits_for_a_pending_replacement() {
    let id = item(3);
    let mut history = requested_card(&id);
    history.push(disabled(&id));
    TestCase::<DestroyVaultItem>::new()
        .given(history.clone())
        .when(DestroyVaultItem { item_id: id.clone() })
        .then_error(ItemCommandError::ReplacementPending { item_id: id.clone() });
    history.push(replacement_tokenized(&id, "token-ref-2", 1));
    TestCase::<DestroyVaultItem>::new()
        .given(history.clone())
        .when(DestroyVaultItem { item_id: id.clone() })
        .then_error(ItemCommandError::ReplacementPending { item_id: id.clone() });
    history.extend([
        replacement_verified(&id, "token-ref-2", 1),
        replacement_completed(&id, 1),
    ]);
    TestCase::<DestroyVaultItem>::new()
        .given(history)
        .when(DestroyVaultItem { item_id: id.clone() })
        .then([destruction_scheduled(&id)]);
}

#[test]
fn evolve_refuses_out_of_order_replacement_events() {
    let id = item(3);
    let active = item_with(active_card(&id));
    assert_eq!(
        active
            .clone()
            .evolve(&replacement_requested(&id, "capture-2", 2))
            .unwrap_err(),
        EvolveError::ReplacementOutOfOrder
    );
    assert_eq!(
        active
            .clone()
            .evolve(&replacement_tokenized(&id, "token-ref-2", 1))
            .unwrap_err(),
        EvolveError::ReplacementOutOfOrder
    );
    assert_eq!(
        item_with(requested_card(&id))
            .evolve(&replacement_requested(&id, "capture-3", 2))
            .unwrap_err(),
        EvolveError::ReplacementOutOfOrder
    );
    // An approval needs a held token, and it must be that token.
    assert_eq!(
        item_with(requested_card(&id))
            .evolve(&replacement_verified(&id, "token-ref-2", 1))
            .unwrap_err(),
        EvolveError::ReplacementOutOfOrder
    );
    assert_eq!(
        item_with(awaiting_approval(&id))
            .evolve(&replacement_verified(&id, "token-ref-9", 1))
            .unwrap_err(),
        EvolveError::ReplacementOutOfOrder
    );
    assert_eq!(
        active
            .evolve(&replacement_failed(&id, 1, ReplacementFailureReason::CardDeclined))
            .unwrap_err(),
        EvolveError::ReplacementOutOfOrder
    );
}

#[test]
fn an_active_login_requires_a_stored_secret_during_replay_and_restore() {
    let id = item(1);
    assert_eq!(
        replay([login_reserved(&id), activated(&id)]),
        Err(EvolveError::InvalidState(crate::StateInvariantError("secret_stored")))
    );
    let active = item_with(active_login(&id));
    let mut snapshot = active.as_ref().clone();
    assert_eq!(ItemState::try_from(snapshot.clone()), Ok(active));
    snapshot.secret_ref = None;
    assert_eq!(
        ItemState::try_from(snapshot),
        Err(crate::StateInvariantError("secret_stored"))
    );
}

#[test]
fn a_card_snapshot_cannot_drop_its_lifecycle_or_restore_a_partial_replacement() {
    let card = item_with(active_card(&item(1)));
    let mut snapshot = card.as_ref().clone();
    snapshot.lifecycle = None;
    assert_eq!(
        ItemState::try_from(snapshot),
        Err(crate::StateInvariantError("lifecycle"))
    );
    let mut snapshot = card.as_ref().clone();
    snapshot.replacement_number = Some(1);
    snapshot.replacement_token_ref = Some("replacement".to_owned());
    assert_eq!(
        ItemState::try_from(snapshot),
        Err(crate::StateInvariantError("replacement details"))
    );
}

#[test]
fn exhausted_secret_versions_cannot_wrap_to_the_first_version() {
    let id = item(1);
    let mut snapshot = item_with(active_login(&id)).as_ref().clone();
    snapshot.secret_version = Some(u32::MAX);
    TestCase::<ReplaceVaultItemSecret>::new()
        .given_state(ItemState::try_from(snapshot).unwrap())
        .when(ReplaceVaultItemSecret {
            item_id: id.clone(),
            secret_ref: SecretRef::parse("next").unwrap(),
            version: SecretVersion::FIRST,
        })
        .then_error(ItemCommandError::SecretVersionsExhausted { item_id: id });
}
