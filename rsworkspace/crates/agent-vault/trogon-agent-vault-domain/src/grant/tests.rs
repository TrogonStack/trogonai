use buffa::EnumValue;
use trogon_decider::Evolve;
use trogon_decider_testing::TestCase;
use trogonai_agent_vault_proto::{VaultUseGrantEventCase, types_v1alpha1, v1alpha1};

use super::*;
use crate::domain::{ItemId, ItemKind, UseKind};
use crate::evidence::{EvidenceError, GrantEvidence};
use crate::test_support::*;

fn grant_cmd(id: &ItemId, kind: ItemKind, use_kind: UseKind, events: Vec<v1alpha1::VaultItemEvent>) -> GrantVaultUse {
    GrantVaultUse::new(grant_evidence(id, kind, events), agent(), use_kind).unwrap()
}

#[test]
fn owner_lets_the_bot_sign_in_with_a_login() {
    let id = item(1);
    TestCase::<GrantVaultUse>::new()
        .given_no_history()
        .when(grant_cmd(&id, ItemKind::Login, UseKind::LoginSignIn, active_login(&id)))
        .then([granted(&id, UseKind::LoginSignIn)]);
}

#[test]
fn every_item_kind_has_its_own_grant() {
    let env = item(2);
    TestCase::<GrantVaultUse>::new()
        .given_no_history()
        .when(grant_cmd(
            &env,
            ItemKind::EnvironmentSecret,
            UseKind::EnvironmentBind,
            active_env(&env, "OPENAI_API_KEY"),
        ))
        .then([granted(&env, UseKind::EnvironmentBind)]);
    let card = item(3);
    TestCase::<GrantVaultUse>::new()
        .given_no_history()
        .when(grant_cmd(
            &card,
            ItemKind::PaymentCard,
            UseKind::CardCharge,
            active_card(&card),
        ))
        .then([granted(&card, UseKind::CardCharge)]);
    let contact = item(4);
    TestCase::<GrantVaultUse>::new()
        .given_no_history()
        .when(grant_cmd(
            &contact,
            ItemKind::Contact,
            UseKind::ContactFill,
            active_contact(&contact),
        ))
        .then([granted(&contact, UseKind::ContactFill)]);
}

#[test]
fn reject_a_use_that_does_not_fit_the_item() {
    let id = item(1);
    let evidence = grant_evidence(&id, ItemKind::Login, active_login(&id));
    assert_eq!(
        GrantVaultUse::new(evidence, agent(), UseKind::CardCharge),
        Err(GrantVaultUseError::UseKindMismatch {
            use_kind: "card_charge",
            item_kind: "login",
        })
    );
}

#[test]
fn reject_a_second_live_grant() {
    let id = item(1);
    let command = grant_cmd(&id, ItemKind::Login, UseKind::LoginSignIn, active_login(&id));
    let grant_id = command.grant_id().clone();
    TestCase::<GrantVaultUse>::new()
        .given([granted(&id, UseKind::LoginSignIn)])
        .when(command)
        .then_error(GrantVaultUseError::AlreadyGranted { grant_id });
}

#[test]
fn a_revoked_grant_can_be_granted_again() {
    let id = item(1);
    TestCase::<GrantVaultUse>::new()
        .given([granted(&id, UseKind::LoginSignIn), revoked(&id, UseKind::LoginSignIn)])
        .when(grant_cmd(&id, ItemKind::Login, UseKind::LoginSignIn, active_login(&id)))
        .then([granted(&id, UseKind::LoginSignIn)]);
}

#[test]
fn the_grant_id_is_derived_from_item_agent_and_use() {
    let id = item(1);
    let command = grant_cmd(&id, ItemKind::Login, UseKind::LoginSignIn, active_login(&id));
    assert_eq!(command.grant_id(), &grant(&id, UseKind::LoginSignIn));
    assert_ne!(command.grant_id(), &grant(&item(2), UseKind::LoginSignIn));
}

#[test]
fn owner_revokes_a_grant() {
    let id = item(1);
    TestCase::<RevokeVaultUseGrant>::new()
        .given([granted(&id, UseKind::LoginSignIn)])
        .when(RevokeVaultUseGrant {
            grant_id: grant(&id, UseKind::LoginSignIn),
        })
        .then([revoked(&id, UseKind::LoginSignIn)]);
}

#[test]
fn reject_revoking_a_grant_that_is_not_live() {
    let id = item(1);
    let grant_id = grant(&id, UseKind::LoginSignIn);
    TestCase::<RevokeVaultUseGrant>::new()
        .given_no_history()
        .when(RevokeVaultUseGrant {
            grant_id: grant_id.clone(),
        })
        .then_error(RevokeVaultUseGrantError::NotLive {
            grant_id: grant_id.clone(),
        });
    TestCase::<RevokeVaultUseGrant>::new()
        .given([granted(&id, UseKind::LoginSignIn), revoked(&id, UseKind::LoginSignIn)])
        .when(RevokeVaultUseGrant {
            grant_id: grant_id.clone(),
        })
        .then_error(RevokeVaultUseGrantError::NotLive { grant_id });
}

#[test]
fn grant_evidence_needs_an_open_owned_vault_and_an_active_item() {
    let id = item(1);
    let owned = vault_with([opened(), admitted(&id, ItemKind::Login, None)]);
    let active = item_with(active_login(&id));
    assert!(GrantEvidence::from_streams(&owned, &active, &owner()).is_ok());
    assert_eq!(
        GrantEvidence::from_streams(&owned, &active, &stranger()).unwrap_err(),
        EvidenceError::NotOwner { principal: stranger() }
    );
    assert_eq!(
        GrantEvidence::from_streams(&vault_with([]), &active, &owner()).unwrap_err(),
        EvidenceError::VaultNotOpen
    );
    let closed_vault = vault_with([opened(), admitted(&id, ItemKind::Login, None), released(&id), closed()]);
    assert_eq!(
        GrantEvidence::from_streams(&closed_vault, &active, &owner()).unwrap_err(),
        EvidenceError::VaultNotOpen
    );
    assert_eq!(
        GrantEvidence::from_streams(&owned, &item_with([]), &owner()).unwrap_err(),
        EvidenceError::ItemNotFound
    );
    let reserved = item_with([login_reserved(&id)]);
    assert_eq!(
        GrantEvidence::from_streams(&owned, &reserved, &owner()).unwrap_err(),
        EvidenceError::ItemNotActive { item_id: id.clone() }
    );
    let released_vault = vault_with([opened(), admitted(&id, ItemKind::Login, None), released(&id)]);
    assert_eq!(
        GrantEvidence::from_streams(&released_vault, &active, &owner()).unwrap_err(),
        EvidenceError::ItemNotAdmitted { item_id: id.clone() }
    );
}

#[test]
fn evolve_rejects_impossible_grant_histories() {
    let id = item(1);
    let replay = |events: Vec<v1alpha1::VaultUseGrantEvent>| {
        events
            .into_iter()
            .try_fold(GrantState::default(), |state, event| state.evolve(&event))
    };
    let on = || granted(&id, UseKind::LoginSignIn);
    let off = || revoked(&id, UseKind::LoginSignIn);
    assert_eq!(
        replay(vec![v1alpha1::VaultUseGrantEvent::default()]).unwrap_err(),
        EvolveError::MissingEvent
    );
    assert_eq!(replay(vec![on(), on()]).unwrap_err(), EvolveError::AlreadyLive);
    assert_eq!(replay(vec![on(), off(), off()]).unwrap_err(), EvolveError::NotLive);
    assert_eq!(
        replay(vec![on(), revoked(&id, UseKind::CardCharge)]).unwrap_err(),
        EvolveError::ForeignGrant
    );
    assert_eq!(replay(vec![off()]).unwrap_err(), EvolveError::ForeignGrant);
    let missing = v1alpha1::VaultUseGrantEvent {
        event: Some(v1alpha1::VaultUseGranted::default().into()),
    };
    assert_eq!(
        replay(vec![missing]).unwrap_err(),
        EvolveError::MissingField("grant_id")
    );
}

#[test]
fn grant_state_tracks_liveness_and_routes_events() {
    let id = item(1);
    let live = grant_with([granted(&id, UseKind::LoginSignIn)]);
    assert!(live.is_live());
    assert_eq!(live.item_id(), Some(id.clone()));
    assert_eq!(live.agent_id(), Some(agent()));
    assert_eq!(live.use_kind(), Some(UseKind::LoginSignIn));
    assert_eq!(live.vault_id(), Some(vault()));
    assert_eq!(live.project_id(), Some(project()));
    let dead = grant_with([granted(&id, UseKind::LoginSignIn), revoked(&id, UseKind::LoginSignIn)]);
    assert!(dead.exists());
    assert!(!dead.is_live());
    assert!(trogon_decider_testing::terminal_outcome(&dead).is_none());
    assert!(event_grant_id(&granted(&id, UseKind::LoginSignIn)).is_some());
    assert!(event_grant_id(&v1alpha1::VaultUseGrantEvent::default()).is_none());
}

#[test]
fn grant_reason_codes_are_stable() {
    let g = grant(&item(1), UseKind::LoginSignIn);
    assert_eq!(
        GrantVaultUseError::AlreadyGranted { grant_id: g.clone() }.reason_code(),
        "GRANT_ALREADY_LIVE"
    );
    assert_eq!(
        GrantVaultUseError::UseKindMismatch {
            use_kind: "a",
            item_kind: "b"
        }
        .reason_code(),
        "USE_KIND_MISMATCH"
    );
    assert_eq!(
        RevokeVaultUseGrantError::NotLive { grant_id: g }.reason_code(),
        "GRANT_NOT_LIVE"
    );
}

#[test]
fn replay_and_restore_keep_the_recorded_grant_id() {
    let recorded = crate::domain::GrantId::parse("grt_70c0acd6-8c74-52f7-865b-da0cb9a70027").unwrap();
    let mut event = granted(&item(1), UseKind::LoginSignIn);
    let Some(VaultUseGrantEventCase::VaultUseGranted(value)) = &mut event.event else {
        panic!("expected VaultUseGranted");
    };
    value.grant_id = recorded.to_proto().into();
    let grant = GrantState::default().evolve(&event).unwrap();
    assert_eq!(grant.grant_id(), Some(recorded));
    let mut snapshot = grant.as_ref().clone();
    snapshot.identity_version = None;
    assert_eq!(GrantState::try_from(snapshot.clone()), Ok(grant));
    snapshot.grant_id = Default::default();
    assert_eq!(
        GrantState::try_from(snapshot),
        Err(crate::StateInvariantError("grant_id"))
    );
}

#[test]
fn reissuing_a_grant_cannot_change_its_item() {
    let id = item(1);
    let grant = grant_with([granted(&id, UseKind::LoginSignIn), revoked(&id, UseKind::LoginSignIn)]);
    let mut event = granted(&id, UseKind::LoginSignIn);
    let Some(VaultUseGrantEventCase::VaultUseGranted(value)) = &mut event.event else {
        panic!("expected VaultUseGranted");
    };
    value.item_id = item(2).to_proto().into();
    assert_eq!(grant.evolve(&event), Err(EvolveError::ForeignGrant));
}

#[test]
fn a_grant_without_an_identity_version_is_v1_and_unknown_versions_are_refused() {
    let id = item(1);
    let granted_under = |identity_version| {
        let mut event = granted(&id, UseKind::LoginSignIn);
        let Some(VaultUseGrantEventCase::VaultUseGranted(granted)) = event.event.as_mut() else {
            panic!("expected VaultUseGranted");
        };
        granted.identity_version = identity_version;
        GrantState::default().evolve(&event)
    };
    assert_eq!(
        granted_under(None).unwrap(),
        grant_with([granted(&id, UseKind::LoginSignIn)])
    );
    for unknown in [
        types_v1alpha1::GrantIdentityVersion::GRANT_IDENTITY_VERSION_UNSPECIFIED.into(),
        EnumValue::from(99),
    ] {
        assert_eq!(
            granted_under(Some(unknown)).unwrap_err(),
            EvolveError::UnknownIdentityVersion
        );
        let mut snapshot = grant_with([granted(&id, UseKind::LoginSignIn)]).as_ref().clone();
        snapshot.identity_version = Some(unknown);
        assert_eq!(
            GrantState::try_from(snapshot),
            Err(crate::StateInvariantError("identity_version"))
        );
    }
}
