use super::*;

#[test]
fn a_credential_is_not_printable_and_not_empty() {
    assert_eq!(Credential::new(""), Err(GatewayIdError::Credential));

    let credential = Credential::new("sk-live-secret").expect("non-empty");
    assert_eq!(credential.expose(), "sk-live-secret");

    let shown = format!("{credential:?}");
    assert_eq!(shown, "Credential(14 bytes redacted)");
    assert!(!shown.contains("secret"));
}

#[test]
fn a_generation_id_is_prefixed_and_exactly_sized() {
    let valid = "gen_ABCDEFGHJKMNPQRSTVWXYZ0123";
    assert_eq!(valid.len(), 30);
    assert_eq!(GenerationId::parse(valid).unwrap().as_str(), valid);

    for raw in [
        "",
        "gen_",
        "ABCDEFGHJKMNPQRSTVWXYZ0123",
        "gen_ABCDEFGHJKMNPQRSTVWXYZ012",
        "gen_ABCDEFGHJKMNPQRSTVWXYZ01234",
    ] {
        assert_eq!(GenerationId::parse(raw), Err(GatewayIdError::GenerationId));
    }
}

#[test]
fn the_ambiguous_letters_are_refused() {
    for confusable in ['I', 'L', 'O', 'U'] {
        let raw = format!("gen_{confusable}BCDEFGHJKMNPQRSTVWXYZ0123");
        assert_eq!(
            GenerationId::parse(&raw),
            Err(GatewayIdError::GenerationId),
            "{confusable} reads as another digit"
        );
    }
    assert_eq!(
        GenerationId::parse("gen_abcdefghjkmnpqrstvwxyz0123"),
        Err(GatewayIdError::GenerationId),
        "the alphabet is uppercase"
    );
}

#[test]
fn a_team_identifier_never_needs_percent_encoding() {
    assert_eq!(TeamId::parse("team_abc123").unwrap().as_str(), "team_abc123");
    assert_eq!(TeamId::parse("my-team").unwrap().as_str(), "my-team");
    assert_eq!(TeamId::parse(&"a".repeat(128)).unwrap().as_str().len(), 128);

    for raw in ["", &"a".repeat(129), "my team", "team/other", "team?x=1", "tëam"] {
        assert_eq!(TeamId::parse(raw), Err(GatewayIdError::Team), "{raw}");
    }
}

#[test]
fn a_utc_instant_parses_to_milliseconds() {
    assert_eq!(
        GatewayTimestamp::parse("2026-04-01T12:11:07Z").unwrap().as_millis(),
        1_775_045_467_000
    );
    assert_eq!(
        GatewayTimestamp::parse("2026-04-01T12:11:07.123456Z")
            .unwrap()
            .as_millis(),
        1_775_045_467_123
    );
    assert_eq!(GatewayTimestamp::parse("1970-01-01T00:00:00Z").unwrap().as_millis(), 0);
}

#[test]
fn a_short_fraction_scales_rather_than_truncating() {
    assert_eq!(
        GatewayTimestamp::parse("2026-04-01T12:11:07.5Z").unwrap().as_millis(),
        1_775_045_467_500
    );
    assert_eq!(
        GatewayTimestamp::parse("2026-04-01T12:11:07.05Z").unwrap().as_millis(),
        1_775_045_467_050
    );
}

#[test]
fn a_leap_day_is_accepted_only_in_a_leap_year() {
    assert!(GatewayTimestamp::parse("2024-02-29T00:00:00Z").is_ok());
    assert!(GatewayTimestamp::parse("2000-02-29T00:00:00Z").is_ok());
    assert!(GatewayTimestamp::parse("2026-02-29T00:00:00Z").is_err());
    assert!(GatewayTimestamp::parse("1900-02-29T00:00:00Z").is_err());
}

#[test]
fn anything_other_than_a_utc_instant_is_refused() {
    for raw in [
        "",
        "2026-02-30T12:11:07Z",
        "2026-04-01T12:11:07+00:00",
        "2026-04-01T12:11:07",
        "2026-04-01T12:11:07.Z",
        "2026-04-01T12:11:07.1234567890Z",
        "2026-04-01T24:00:00Z",
        "2026-04-01T12:60:00Z",
        "2026-04-01T12:11:60Z",
        "2026-13-01T12:11:07Z",
        "2026-00-01T12:11:07Z",
        "2026-04-00T12:11:07Z",
        "1969-12-31T23:59:59Z",
        "2026/04/01T12:11:07Z",
        "2026-04-01T12:11:07Zx",
    ] {
        assert!(GatewayTimestamp::parse(raw).is_err(), "{raw} should not parse");
    }
}

#[test]
fn no_mutation_of_a_valid_instant_panics_the_parser() {
    const VALID: &str = "2026-04-01T12:11:07.123456789Z";
    let alphabet = b"0129-:.TZz+x/ \x00\x7f";

    for position in 0..VALID.len() {
        for &byte in alphabet {
            let mut bytes = VALID.as_bytes().to_vec();
            bytes[position] = byte;
            if let Ok(text) = std::str::from_utf8(&bytes) {
                let _ = GatewayTimestamp::parse(text);
            }
        }
    }

    for length in 0..=VALID.len() {
        let _ = GatewayTimestamp::parse(&VALID[..length]);
    }

    for suffix in ["", ".", ".Z", "Z", ".0000000000Z", "\u{85}", "\u{2028}"] {
        let _ = GatewayTimestamp::parse(&format!("2026-04-01T12:11:07{suffix}"));
        let _ = GatewayTimestamp::parse(&format!("9999-12-31T23:59:59{suffix}"));
    }
}
