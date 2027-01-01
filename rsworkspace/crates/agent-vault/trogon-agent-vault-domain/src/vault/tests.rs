use buffa::EnumValue;
use trogon_decider::Evolve;
use trogon_decider_testing::TestCase;
use trogonai_agent_vault_proto::{AgentVaultEventCase, types_v1alpha1, v1alpha1};

use super::*;
use crate::domain::{ItemKind, PrincipalId, ProjectId, VaultId};
use crate::test_support::*;

fn open() -> OpenAgentVault {
    OpenAgentVault::new(project(), owner())
}

fn admit(item_id: crate::domain::ItemId, admission: Admission) -> AdmitVaultItem {
    AdmitVaultItem {
        vault_id: vault(),
        owner: owner(),
        item_id,
        admission,
    }
}

#[test]
fn open_derives_one_vault_id_per_project_and_owner() {
    assert_eq!(open().vault_id(), &vault());
    let other = OpenAgentVault::new(ProjectId::parse("proj_2").unwrap(), owner());
    assert_ne!(other.vault_id(), &vault());
    let other = OpenAgentVault::new(project(), PrincipalId::parse("person_2").unwrap());
    assert_ne!(other.vault_id(), &vault());
}

#[test]
fn owner_opens_a_vault() {
    TestCase::<OpenAgentVault>::new()
        .given_no_history()
        .when(open())
        .then([opened()]);
}

#[test]
fn reject_a_second_open_vault_for_the_same_owner_and_project() {
    TestCase::<OpenAgentVault>::new()
        .given([opened()])
        .when(open())
        .then_error(OpenAgentVaultError::AlreadyOpen { vault_id: vault() });
}

#[test]
fn a_closed_vault_opens_again_on_the_same_stream() {
    TestCase::<OpenAgentVault>::new()
        .given([opened(), closed()])
        .when(open())
        .then([opened()]);
}

#[test]
fn owner_admits_a_login() {
    let item_id = item(1);
    TestCase::<AdmitVaultItem>::new()
        .given([opened()])
        .when(admit(item_id.clone(), Admission::Login))
        .then([admitted(&item_id, ItemKind::Login, None)]);
}

#[test]
fn owner_admits_an_environment_secret_with_its_variable_name() {
    let item_id = item(2);
    TestCase::<AdmitVaultItem>::new()
        .given([opened()])
        .when(admit(
            item_id.clone(),
            Admission::EnvironmentSecret(var("OPENAI_API_KEY")),
        ))
        .then([admitted(&item_id, ItemKind::EnvironmentSecret, Some("OPENAI_API_KEY"))]);
}

#[test]
fn owner_admits_a_card_and_a_contact() {
    TestCase::<AdmitVaultItem>::new()
        .given([opened()])
        .when(admit(item(3), Admission::PaymentCard))
        .then([admitted(&item(3), ItemKind::PaymentCard, None)]);
    TestCase::<AdmitVaultItem>::new()
        .given([opened()])
        .when(admit(item(4), Admission::Contact))
        .then([admitted(&item(4), ItemKind::Contact, None)]);
}

#[test]
fn reject_admission_to_a_vault_that_is_not_open() {
    TestCase::<AdmitVaultItem>::new()
        .given_no_history()
        .when(admit(item(1), Admission::Login))
        .then_error(AdmitVaultItemError::VaultNotOpen { vault_id: vault() });
    TestCase::<AdmitVaultItem>::new()
        .given([opened(), closed()])
        .when(admit(item(1), Admission::Login))
        .then_error(AdmitVaultItemError::VaultNotOpen { vault_id: vault() });
}

#[test]
fn reject_admission_by_someone_who_does_not_own_the_vault() {
    let mut command = admit(item(1), Admission::Login);
    command.owner = stranger();
    TestCase::<AdmitVaultItem>::new()
        .given([opened()])
        .when(command)
        .then_error(AdmitVaultItemError::NotOwner {
            vault_id: vault(),
            principal: stranger(),
        });
}

#[test]
fn reject_admitting_the_same_item_twice() {
    TestCase::<AdmitVaultItem>::new()
        .given([opened(), admitted(&item(1), ItemKind::Login, None)])
        .when(admit(item(1), Admission::Login))
        .then_error(AdmitVaultItemError::ItemAlreadyAdmitted {
            vault_id: vault(),
            item_id: item(1),
        });
}

#[test]
fn reject_a_duplicate_live_variable_name() {
    TestCase::<AdmitVaultItem>::new()
        .given([
            opened(),
            admitted(&item(2), ItemKind::EnvironmentSecret, Some("OPENAI_API_KEY")),
        ])
        .when(admit(item(5), Admission::EnvironmentSecret(var("OPENAI_API_KEY"))))
        .then_error(AdmitVaultItemError::VariableNameTaken {
            vault_id: vault(),
            variable_name: var("OPENAI_API_KEY"),
        });
}

#[test]
fn a_released_variable_name_can_be_taken_again() {
    TestCase::<AdmitVaultItem>::new()
        .given([
            opened(),
            admitted(&item(2), ItemKind::EnvironmentSecret, Some("OPENAI_API_KEY")),
            released(&item(2)),
        ])
        .when(admit(item(5), Admission::EnvironmentSecret(var("OPENAI_API_KEY"))))
        .then([admitted(&item(5), ItemKind::EnvironmentSecret, Some("OPENAI_API_KEY"))]);
}

#[test]
fn release_removes_an_admitted_item() {
    TestCase::<ReleaseVaultItem>::new()
        .given([opened(), admitted(&item(1), ItemKind::Login, None)])
        .when(ReleaseVaultItem {
            vault_id: vault(),
            item_id: item(1),
        })
        .then([released(&item(1))]);
}

#[test]
fn reject_releasing_an_item_that_is_not_admitted() {
    TestCase::<ReleaseVaultItem>::new()
        .given([opened()])
        .when(ReleaseVaultItem {
            vault_id: vault(),
            item_id: item(1),
        })
        .then_error(ReleaseVaultItemError::ItemNotAdmitted {
            vault_id: vault(),
            item_id: item(1),
        });
}

#[test]
fn owner_closes_an_empty_vault() {
    TestCase::<CloseAgentVault>::new()
        .given([opened()])
        .when(CloseAgentVault {
            vault_id: vault(),
            closer: Closer::Owner(owner()),
        })
        .then([closed()]);
}

#[test]
fn administrator_closes_an_empty_vault() {
    TestCase::<CloseAgentVault>::new()
        .given([opened()])
        .when(CloseAgentVault {
            vault_id: vault(),
            closer: Closer::ProjectAdministrator(stranger()),
        })
        .then([closed()]);
}

#[test]
fn reject_close_while_items_remain() {
    TestCase::<CloseAgentVault>::new()
        .given([opened(), admitted(&item(1), ItemKind::Login, None)])
        .when(CloseAgentVault {
            vault_id: vault(),
            closer: Closer::Owner(owner()),
        })
        .then_error(CloseAgentVaultError::ItemsRemain {
            vault_id: vault(),
            count: 1,
        });
}

#[test]
fn reject_close_by_a_non_owner_who_is_not_an_administrator() {
    TestCase::<CloseAgentVault>::new()
        .given([opened()])
        .when(CloseAgentVault {
            vault_id: vault(),
            closer: Closer::Owner(stranger()),
        })
        .then_error(CloseAgentVaultError::NotOwner {
            vault_id: vault(),
            principal: stranger(),
        });
}

#[test]
fn reject_close_of_a_vault_that_is_not_open() {
    TestCase::<CloseAgentVault>::new()
        .given([opened(), closed()])
        .when(CloseAgentVault {
            vault_id: vault(),
            closer: Closer::Owner(owner()),
        })
        .then_error(CloseAgentVaultError::VaultNotOpen { vault_id: vault() });
}

#[test]
fn every_rejection_has_a_stable_reason_code() {
    let id = vault();
    assert_eq!(
        OpenAgentVaultError::AlreadyOpen { vault_id: id.clone() }.reason_code(),
        "VAULT_ALREADY_OPEN"
    );
    assert_eq!(
        AdmitVaultItemError::VaultNotOpen { vault_id: id.clone() }.reason_code(),
        "VAULT_NOT_OPEN"
    );
    assert_eq!(
        AdmitVaultItemError::NotOwner {
            vault_id: id.clone(),
            principal: owner()
        }
        .reason_code(),
        "NOT_VAULT_OWNER"
    );
    assert_eq!(
        AdmitVaultItemError::ItemAlreadyAdmitted {
            vault_id: id.clone(),
            item_id: item(1)
        }
        .reason_code(),
        "ITEM_ALREADY_ADMITTED"
    );
    assert_eq!(
        AdmitVaultItemError::VariableNameTaken {
            vault_id: id.clone(),
            variable_name: var("A")
        }
        .reason_code(),
        "VARIABLE_NAME_TAKEN"
    );
    assert_eq!(
        ReleaseVaultItemError::ItemNotAdmitted {
            vault_id: id.clone(),
            item_id: item(1)
        }
        .reason_code(),
        "ITEM_NOT_ADMITTED"
    );
    assert_eq!(
        CloseAgentVaultError::VaultNotOpen { vault_id: id.clone() }.reason_code(),
        "VAULT_NOT_OPEN"
    );
    assert_eq!(
        CloseAgentVaultError::NotOwner {
            vault_id: id.clone(),
            principal: owner()
        }
        .reason_code(),
        "NOT_VAULT_OWNER"
    );
    assert_eq!(
        CloseAgentVaultError::ItemsRemain { vault_id: id, count: 2 }.reason_code(),
        "VAULT_HAS_ITEMS"
    );
}

fn replay(events: impl IntoIterator<Item = v1alpha1::AgentVaultEvent>) -> Result<VaultState, EvolveError> {
    events
        .into_iter()
        .try_fold(VaultState::default(), |state, event| state.evolve(&event))
}

#[test]
fn evolve_tracks_open_admitted_items_and_close() {
    let state = replay([opened(), admitted(&item(1), ItemKind::Login, None)]).unwrap();
    assert!(state.is_open());
    assert!(state.admits(&item(1)));
    assert_eq!(state.admitted_kind(&item(1)), Some(ItemKind::Login));
    assert_eq!(state.admitted_count(), 1);
    assert!(state.is_owned_by(&owner()));
    assert_eq!(state.vault_id(), Some(vault()));
    assert_eq!(state.project_id(), Some(project()));
    let state = replay(std::iter::once(opened()).chain(released_after_admit())).unwrap();
    assert_eq!(state.admitted_count(), 0);
    let state = replay([opened(), closed()]).unwrap();
    assert!(!state.is_open());
    assert!(trogon_decider_testing::terminal_outcome(&state).is_none());
}

fn released_after_admit() -> Vec<v1alpha1::AgentVaultEvent> {
    vec![admitted(&item(1), ItemKind::Login, None), released(&item(1))]
}

#[test]
fn evolve_rejects_impossible_histories() {
    assert_eq!(replay([opened(), opened()]).unwrap_err(), EvolveError::AlreadyOpen);
    assert_eq!(replay([closed()]).unwrap_err(), EvolveError::NotOpened);
    assert_eq!(replay([opened(), closed(), closed()]).unwrap_err(), EvolveError::Closed);
    assert_eq!(
        replay([opened(), admitted(&item(1), ItemKind::Login, None), closed()]).unwrap_err(),
        EvolveError::ClosedWithItems
    );
    assert_eq!(
        replay([
            opened(),
            admitted(&item(1), ItemKind::Login, None),
            admitted(&item(1), ItemKind::Login, None)
        ])
        .unwrap_err(),
        EvolveError::DuplicateItem
    );
    assert_eq!(
        replay([opened(), released(&item(1))]).unwrap_err(),
        EvolveError::UnknownItem
    );
    assert_eq!(
        replay([v1alpha1::AgentVaultEvent::default()]).unwrap_err(),
        EvolveError::MissingEvent
    );
}

#[test]
fn evolve_rejects_events_of_another_vault_and_a_changed_identity() {
    let other_vault = crate::domain::VaultId::derive(&project(), &stranger());
    let foreign = v1alpha1::AgentVaultEvent {
        event: Some(
            v1alpha1::AgentVaultClosed {
                vault_id: other_vault.to_proto().into(),
            }
            .into(),
        ),
    };
    assert_eq!(replay([opened(), foreign]).unwrap_err(), EvolveError::ForeignVault);

    let reopened_elsewhere = v1alpha1::AgentVaultEvent {
        event: Some(
            v1alpha1::AgentVaultOpened {
                vault_id: vault().to_proto().into(),
                project_id: project().to_proto().into(),
                owner_principal_id: stranger().to_proto().into(),
                identity_version: Some(VaultId::IDENTITY_VERSION.into()),
            }
            .into(),
        ),
    };
    assert_eq!(
        replay([opened(), closed(), reopened_elsewhere]).unwrap_err(),
        EvolveError::ReopenedUnderAnotherIdentity
    );
}

#[test]
fn evolve_reports_a_missing_field() {
    let missing = v1alpha1::AgentVaultEvent {
        event: Some(v1alpha1::AgentVaultOpened::default().into()),
    };
    assert_eq!(replay([missing]).unwrap_err(), EvolveError::MissingField("vault_id"));
}

#[test]
fn an_environment_secret_requires_its_name_at_admission_and_restore() {
    let id = item(1);
    assert_eq!(
        replay([opened(), admitted(&id, ItemKind::EnvironmentSecret, None)]),
        Err(EvolveError::InvalidState(crate::StateInvariantError("variable_name")))
    );
    let valid = vault_with([opened(), admitted(&id, ItemKind::EnvironmentSecret, Some("NAME"))]);
    let mut snapshot = valid.as_ref().clone();
    assert_eq!(VaultState::try_from(snapshot.clone()), Ok(valid));
    snapshot.items[0].variable_name = None;
    assert_eq!(
        VaultState::try_from(snapshot),
        Err(crate::StateInvariantError("variable_name"))
    );
}

#[test]
fn replay_rejects_duplicate_live_variable_names() {
    assert_eq!(
        replay([
            opened(),
            admitted(&item(1), ItemKind::EnvironmentSecret, Some("NAME")),
            admitted(&item(2), ItemKind::EnvironmentSecret, Some("NAME")),
        ]),
        Err(EvolveError::InvalidState(crate::StateInvariantError("variable_name")))
    );
}

#[test]
fn replay_and_restore_keep_the_recorded_vault_id() {
    let recorded = VaultId::parse("vlt_811204f1-c169-5a92-9c7b-e6706fb4d644").unwrap();
    let mut event = opened();
    let Some(AgentVaultEventCase::AgentVaultOpened(value)) = &mut event.event else {
        panic!("expected AgentVaultOpened");
    };
    value.project_id = ProjectId::parse("project-1").unwrap().to_proto().into();
    value.owner_principal_id = PrincipalId::parse("alice").unwrap().to_proto().into();
    value.vault_id = recorded.to_proto().into();
    let vault = replay([event]).unwrap();
    assert_eq!(vault.vault_id(), Some(recorded));
    let mut snapshot = vault.as_ref().clone();
    snapshot.identity_version = None;
    assert_eq!(VaultState::try_from(snapshot), Ok(vault));
}

#[test]
fn a_vault_opened_without_an_identity_version_is_v1_and_unknown_versions_are_refused() {
    let opened_under = |identity_version| {
        let mut event = opened();
        let Some(AgentVaultEventCase::AgentVaultOpened(opened)) = event.event.as_mut() else {
            panic!("expected AgentVaultOpened");
        };
        opened.identity_version = identity_version;
        replay([event])
    };
    assert_eq!(opened_under(None).unwrap(), replay([opened()]).unwrap());
    for unknown in [
        types_v1alpha1::VaultIdentityVersion::VAULT_IDENTITY_VERSION_UNSPECIFIED.into(),
        EnumValue::from(99),
    ] {
        assert_eq!(
            opened_under(Some(unknown)).unwrap_err(),
            EvolveError::UnknownIdentityVersion
        );
        let mut snapshot = vault_with([opened()]).as_ref().clone();
        snapshot.identity_version = Some(unknown);
        assert_eq!(
            VaultState::try_from(snapshot),
            Err(crate::StateInvariantError("identity_version"))
        );
    }
}
