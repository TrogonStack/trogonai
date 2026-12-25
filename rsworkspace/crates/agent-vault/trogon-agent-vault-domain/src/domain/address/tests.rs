use super::*;

fn parts() -> PostalAddressParts {
    PostalAddressParts {
        lines: vec!["  1 Main St ".into(), "Apt 4".into(), "  ".into()],
        locality: Some("Springfield".into()),
        region: Some("IL".into()),
        postal_code: Some("62701".into()),
        country_code: Some("us".into()),
    }
}

#[test]
fn a_full_address_is_trimmed_and_the_country_normalized() {
    let address = PostalAddress::parse(parts()).unwrap();
    assert_eq!(address.lines(), ["1 Main St", "Apt 4"]);
    assert_eq!(address.locality(), Some("Springfield"));
    assert_eq!(address.country().unwrap().as_str(), "US");
    assert_eq!(address.country().unwrap().english_name(), "United States");
}

#[test]
fn blank_parts_are_dropped_and_an_all_blank_address_is_refused() {
    let blank = PostalAddressParts {
        lines: vec![" ".into()],
        locality: Some(String::new()),
        ..PostalAddressParts::default()
    };
    assert_eq!(PostalAddress::parse(blank), Err(AddressError::Empty));
}

#[test]
fn an_unassigned_or_malformed_country_is_refused() {
    for raw in ["ZZ", "USA", "U", "1A", "XK"] {
        let mut bad = parts();
        bad.country_code = Some(raw.into());
        assert_eq!(PostalAddress::parse(bad), Err(AddressError::UnknownCountry), "{raw}");
    }
}

#[test]
fn more_than_three_lines_or_an_oversized_part_is_refused() {
    let mut many = parts();
    many.lines = vec!["a".into(), "b".into(), "c".into(), "d".into()];
    assert_eq!(PostalAddress::parse(many), Err(AddressError::TooManyLines));
    let mut long = parts();
    long.postal_code = Some("9".repeat(33));
    assert!(matches!(
        PostalAddress::parse(long),
        Err(AddressError::Text(TextFieldError::TooLong {
            field: "postal_code",
            ..
        }))
    ));
}

#[test]
fn a_control_character_is_refused_without_echoing_it() {
    let mut bad = parts();
    bad.locality = Some("Spring\nfield".into());
    assert_eq!(
        PostalAddress::parse(bad),
        Err(AddressError::Text(TextFieldError::ContainsControlCharacter {
            field: "locality"
        }))
    );
}

#[test]
fn debug_output_names_no_part_of_the_address() {
    let rendered = format!("{:?}", PostalAddress::parse(parts()).unwrap());
    assert!(!rendered.contains("Main"));
    assert!(!rendered.contains("62701"));
}

#[test]
fn every_listed_code_is_two_upper_case_letters_and_unique() {
    let mut seen = std::collections::HashSet::new();
    for country in CountryCode::all() {
        assert_eq!(country.as_str().len(), 2);
        assert!(country.as_str().bytes().all(|b| b.is_ascii_uppercase()));
        assert!(seen.insert(country), "duplicate {country}");
        assert_eq!(CountryCode::parse(country.as_str()), Ok(country));
    }
}
