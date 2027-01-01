use super::*;
use crate::constants::MAX_WEBSITES;

#[test]
fn text_ids_are_bounded_and_never_echo_the_input() {
    assert_eq!(
        ProjectId::parse("").unwrap_err(),
        TextFieldError::Empty { field: "project_id" }
    );
    assert!(matches!(
        PrincipalId::parse("x".repeat(129)).unwrap_err(),
        TextFieldError::TooLong { max: 128, .. }
    ));
    assert!(matches!(
        AgentId::parse("bad\nid").unwrap_err(),
        TextFieldError::ContainsControlCharacter { .. }
    ));
    assert!(PrincipalId::parse("x".repeat(128)).is_ok());
    assert_eq!(
        SecretRef::parse("super-secret-value\n"),
        Err(TextFieldError::ContainsControlCharacter { field: "secret_ref" })
    );
}

#[test]
fn text_ids_round_trip_through_proto() {
    let id = ProfileId::parse("profile_1").unwrap();
    assert_eq!(ProfileId::try_from(&id.to_proto()).unwrap(), id);
    assert!(id.matches(&id.to_proto()));
    assert!(!id.matches(&ProfileId::parse("profile_2").unwrap().to_proto()));
}

/// Changing the derivation breaks every stored vault id, so this must never change.
#[test]
fn the_vault_id_of_an_owner_is_pinned() {
    let project = ProjectId::parse("project-1").unwrap();
    let owner = PrincipalId::parse("alice").unwrap();
    assert_eq!(
        VaultId::derive(&project, &owner).as_str(),
        "vlt_79321af0-ce2b-5ab4-9c30-b852400918ab"
    );
}

/// Changing the derivation would grant every live grant again on an empty stream.
#[test]
fn the_grant_id_of_a_use_is_pinned() {
    let item = ItemId::parse("itm_018f0000-0000-7000-8000-000000000001").unwrap();
    let agent = AgentId::parse("agent_9").unwrap();
    assert_eq!(
        GrantId::derive(&item, UseKind::LoginSignIn, &agent).as_str(),
        "grt_c993aa63-c6ef-5697-8e19-2cdb223c6737"
    );
}

#[test]
fn uuid_ids_check_their_version() {
    let project = ProjectId::parse("project_1").unwrap();
    let owner = PrincipalId::parse("person_1").unwrap();
    let vault = VaultId::derive(&project, &owner);
    assert_eq!(vault, VaultId::derive(&project, &owner));
    assert_ne!(
        vault,
        VaultId::derive(&project, &PrincipalId::parse("person_2").unwrap())
    );
    assert_eq!(VaultId::parse(vault.as_ref()).unwrap(), vault);
    assert!(matches!(VaultId::parse("not-a-uuid"), Err(UuidIdError::NotUuid { .. })));
    // A v4 UUID is neither a derived nor a minted id.
    let v4 = "550e8400-e29b-41d4-a716-446655440000";
    assert!(matches!(
        VaultId::parse(&format!("vlt_{v4}")),
        Err(UuidIdError::WrongVersion { .. })
    ));
    assert!(matches!(
        ItemId::parse(&format!("itm_{v4}")),
        Err(UuidIdError::WrongVersion { .. })
    ));
    // A v5 id is not a minted v7 id.
    assert!(matches!(
        ItemId::parse(&format!("itm_{}", vault.as_uuid())),
        Err(UuidIdError::WrongVersion { .. })
    ));
    assert!(VaultId::try_from(&vault.to_proto()).is_ok());
}

#[test]
fn uuid_ids_use_typed_object_ids_at_wire_boundaries() {
    let item = ItemId::parse("itm_018f0000-0000-7000-8000-000000000001").unwrap();
    let object_id = "itm_018f0000-0000-7000-8000-000000000001";

    assert_eq!(item.to_string(), object_id);
    assert_eq!(item.as_str(), object_id);
    assert_eq!(item.object_id(), object_id);
    assert_eq!(ItemId::parse(object_id).unwrap(), item);
    assert_eq!(object_id.parse::<ItemId>().unwrap(), item);
    assert_eq!(item.to_proto().value, object_id);
    assert!(item.matches(&item.to_proto()));
    assert!(ItemId::parse("018f0000-0000-7000-8000-000000000001").is_err());
}

#[test]
fn grant_ids_follow_item_agent_and_use() {
    let item = ItemId::from_uuid(uuid::Uuid::now_v7()).unwrap();
    let agent = AgentId::parse("agent_9").unwrap();
    let a = GrantId::derive(&item, UseKind::LoginSignIn, &agent);
    assert_eq!(a, GrantId::derive(&item, UseKind::LoginSignIn, &agent));
    assert_ne!(a, GrantId::derive(&item, UseKind::EnvironmentBind, &agent));
    assert_ne!(
        a,
        GrantId::derive(&item, UseKind::LoginSignIn, &AgentId::parse("agent_8").unwrap())
    );
}

#[test]
fn websites_are_non_empty_unique_and_bounded() {
    assert_eq!(Websites::parse(Vec::<String>::new()).unwrap_err(), WebsitesError::Empty);
    assert!(matches!(
        Websites::parse(["a.example.com", "a.example.com"]).unwrap_err(),
        WebsitesError::Duplicate { .. }
    ));
    let many: Vec<String> = (0..=MAX_WEBSITES).map(|n| format!("site{n}.example.com")).collect();
    assert_eq!(
        Websites::parse(many).unwrap_err(),
        WebsitesError::TooMany { max: MAX_WEBSITES }
    );
    let ok = Websites::parse(["a.example.com", "b.example.com"]).unwrap();
    assert_eq!(ok.as_slice().len(), 2);
    assert!(ok.contains(&Website::parse("a.example.com").unwrap()));
    assert_eq!(
        ok.to_proto(),
        vec!["a.example.com".to_string(), "b.example.com".to_string()]
    );
    assert!(matches!(Websites::parse([""]).unwrap_err(), WebsitesError::Invalid(_)));
}

#[test]
fn variable_names_are_identifiers() {
    assert_eq!(
        VariableName::parse("OPENAI_API_KEY").unwrap().as_str(),
        "OPENAI_API_KEY"
    );
    assert!(VariableName::parse("_x1").is_ok());
    for bad in ["1ABC", "A-B", "A B", "A=B"] {
        assert!(matches!(
            VariableName::parse(bad).unwrap_err(),
            VariableNameError::NotAnIdentifier { .. }
        ));
    }
    assert!(matches!(
        VariableName::parse("").unwrap_err(),
        VariableNameError::Text(_)
    ));
    // Case is kept.
    assert_ne!(VariableName::parse("Key").unwrap(), VariableName::parse("KEY").unwrap());
}

#[test]
fn secret_versions_start_at_one_and_count_up() {
    assert_eq!(SecretVersion::new(0).unwrap_err(), SecretVersionError::Zero);
    assert_eq!(SecretVersion::FIRST.get(), 1);
    assert_eq!(SecretVersion::FIRST.next().unwrap().get(), 2);
    assert_eq!(
        SecretVersion::new(u32::MAX).unwrap().next().unwrap_err(),
        SecretVersionError::Exhausted
    );
}

#[test]
fn last_four_is_exactly_four_digits() {
    assert_eq!(LastFour::parse("4242").unwrap().as_str(), "4242");
    for bad in ["", "424", "42424", "42a2", "4 42"] {
        assert!(LastFour::parse(bad).is_err());
    }
    // The refusal does not echo the input, so a pasted full number stays out of logs.
    assert!(LastFour::parse("4111111111111111").is_err());
}

#[test]
fn card_expiry_is_a_real_month_and_year() {
    assert!(CardExpiry::new(12, 2030).is_ok());
    assert_eq!(
        CardExpiry::new(0, 2030).unwrap_err(),
        CardExpiryError::Month { month: 0 }
    );
    assert_eq!(
        CardExpiry::new(13, 2030).unwrap_err(),
        CardExpiryError::Month { month: 13 }
    );
    assert_eq!(
        CardExpiry::new(1, 1999).unwrap_err(),
        CardExpiryError::Year { year: 1999 }
    );
    assert_eq!(
        CardExpiry::new(1, 2201).unwrap_err(),
        CardExpiryError::Year { year: 2201 }
    );
    let expiry = CardExpiry::new(3, 2031).unwrap();
    assert_eq!(CardExpiry::try_from(&expiry.to_proto()).unwrap(), expiry);
    assert_eq!((expiry.month(), expiry.year()), (3, 2031));
}

#[test]
fn money_has_a_currency_and_a_positive_amount() {
    assert!(matches!(Currency::parse("usd"), Err(MoneyError::Currency { .. })));
    assert!(matches!(Currency::parse("US"), Err(MoneyError::Currency { .. })));
    assert_eq!(
        Money::new(0, Currency::parse("USD").unwrap()).unwrap_err(),
        MoneyError::ZeroAmount
    );
    let money = Money::new(2500, Currency::parse("USD").unwrap()).unwrap();
    assert_eq!(money.amount_minor(), 2500);
    assert_eq!(money.currency().as_str(), "USD");
    assert_eq!(Money::try_from(&money.to_proto()).unwrap(), money);
}

#[test]
fn kinds_pair_with_their_uses() {
    for (kind, use_kind) in [
        (ItemKind::Login, UseKind::LoginSignIn),
        (ItemKind::PaymentCard, UseKind::CardCharge),
        (ItemKind::Contact, UseKind::ContactFill),
        (ItemKind::EnvironmentSecret, UseKind::EnvironmentBind),
    ] {
        assert_eq!(kind.use_kind(), use_kind);
        assert_eq!(use_kind.item_kind(), kind);
        assert_eq!(ItemKind::try_from(&kind.to_proto()).unwrap(), kind);
        assert_eq!(UseKind::try_from(&use_kind.to_proto()).unwrap(), use_kind);
    }
    assert!(ItemKind::Login.holds_secret());
    assert!(ItemKind::EnvironmentSecret.holds_secret());
    assert!(!ItemKind::PaymentCard.holds_secret());
    assert!(!ItemKind::Contact.holds_secret());
}

#[test]
fn reasons_round_trip_and_have_names() {
    for reason in [
        UseFailureReason::ItemUnavailable,
        UseFailureReason::GrantRevoked,
        UseFailureReason::CredentialsRejected,
        UseFailureReason::SiteUnreachable,
        UseFailureReason::FillIncomplete,
        UseFailureReason::LeaseUnavailable,
        UseFailureReason::CardDeclined,
        UseFailureReason::ProcessorUnavailable,
        UseFailureReason::SecretUnavailable,
    ] {
        assert_eq!(UseFailureReason::try_from(&reason.to_proto()).unwrap(), reason);
        assert!(!reason.as_str().is_empty());
    }
    assert_eq!(
        SecretWriteFailure::Unavailable.abort_reason(),
        WriteAbortReason::SecretStoreUnavailable
    );
    assert_eq!(
        SecretWriteFailure::Rejected.abort_reason(),
        WriteAbortReason::SecretStoreRejected
    );
}

#[test]
fn origins_are_bare_https_or_local_http_in_canonical_form() {
    assert_eq!(
        Origin::parse("HTTPS://Shop.Example.COM:443").unwrap().as_str(),
        "https://shop.example.com"
    );
    assert_eq!(
        Origin::parse("https://shop.example.com:8443").unwrap().as_str(),
        "https://shop.example.com:8443"
    );
    for dev in [
        "http://localhost:3000",
        "http://app.localhost",
        "http://127.0.0.1:8080",
        "http://[::1]:3000",
    ] {
        assert!(Origin::parse(dev).is_ok(), "{dev}");
    }
    assert_eq!(
        Origin::parse("http://localhost:80").unwrap().as_str(),
        "http://localhost"
    );
    assert!(matches!(
        Origin::parse("http://shop.example.com").unwrap_err(),
        OriginError::InsecureScheme { .. }
    ));
    for bad in [
        "shop.example.com",
        "ftp://shop.example.com",
        "https://shop.example.com/",
        "https://shop.example.com/path",
        "https://shop.example.com?x=1",
        "https://user@shop.example.com",
        "https://shop.example.com:0",
        "https://shop.example.com:99999",
        "https://shop.example.com:",
        "https://",
        "https://[::1]x",
    ] {
        assert!(Origin::parse(bad).is_err(), "{bad}");
    }
    assert!(matches!(Origin::parse("").unwrap_err(), OriginError::Text(_)));
    let site = Website::parse("login.example.com").unwrap();
    assert_eq!(Origin::of_website(&site).as_str(), "https://login.example.com");
}

/// Ids whose text holds a slash must not run into the field beside them.
#[test]
fn a_slash_in_an_id_does_not_move_a_field_boundary() {
    let project = |raw: &str| ProjectId::parse(raw).unwrap();
    let owner = |raw: &str| PrincipalId::parse(raw).unwrap();
    assert_ne!(
        VaultId::derive(&project("a/b"), &owner("c")),
        VaultId::derive(&project("a"), &owner("b/c"))
    );
    assert_ne!(
        VaultId::derive(&project("ab"), &owner("c")),
        VaultId::derive(&project("a"), &owner("bc"))
    );
}
