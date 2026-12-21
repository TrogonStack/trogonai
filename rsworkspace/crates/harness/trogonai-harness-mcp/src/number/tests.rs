use super::*;

fn parsed(lexeme: &str) -> Number {
    Number::parse(lexeme, &Limits::default()).expect("the fixture is a JSON number")
}

fn expect_equivalent(left: &str, right: &str) {
    assert_eq!(parsed(left), parsed(right), "{left} against {right}");
}

#[test]
fn normalization_collapses_signed_zeros_and_padding() {
    expect_equivalent("0", "-0.0e+999");
    expect_equivalent("1", "1.000e0");
    expect_equivalent("9007199254740993", "9.007199254740993e15");
    expect_equivalent("0.12345678901234567890123456789", "12345678901234567890123456789e-29");
}

#[test]
fn precision_beyond_a_double_survives_comparison() {
    assert_eq!(
        parsed("9007199254740992").cmp(&parsed("9007199254740993")),
        Ordering::Less
    );
}

#[test]
fn a_power_of_ten_decides_whether_a_number_is_whole() {
    assert!(parsed("1e3").is_integer());
    assert!(!parsed("1e-3").is_integer());
    assert!(parsed("0").is_integer());
    assert!(parsed("-0.0").is_integer());
}

#[test]
fn divisibility_is_decided_without_floating_point() {
    let divisor = parsed("0.1");
    let limits = Limits::default();
    assert_eq!(
        parsed("0.300000000000000000000000000000").is_multiple_of(&divisor, &limits),
        Ok(true)
    );
    assert_eq!(
        parsed("0.300000000000000000000000000001").is_multiple_of(&divisor, &limits),
        Ok(false)
    );
}

#[test]
fn divisibility_lines_up_numbers_written_at_different_scales() {
    let limits = Limits::default();
    assert_eq!(parsed("1e3").is_multiple_of(&parsed("1e-3"), &limits), Ok(true));
    assert_eq!(parsed("-9").is_multiple_of(&parsed("3"), &limits), Ok(true));
    assert_eq!(parsed("9").is_multiple_of(&parsed("-2"), &limits), Ok(false));
    assert_eq!(parsed("0").is_multiple_of(&parsed("7"), &limits), Ok(true));
    assert_eq!(
        parsed("1").is_multiple_of(&parsed("0"), &limits),
        Err(NumberError::Invalid)
    );
}

#[test]
fn divisibility_refuses_to_expand_past_its_ceiling() {
    let limits = Limits {
        max_expanded_digits: 8,
        ..Limits::default()
    };
    assert_eq!(
        parsed("1e30").is_multiple_of(&parsed("1e-30"), &limits),
        Err(NumberError::LimitExceeded)
    );
}

#[test]
fn signed_magnitudes_order_around_zero() {
    let zero = parsed("0");
    let positive = parsed("0.0000000000000000000000000001");
    let negative = parsed("-0.0000000000000000000000000001");
    assert_eq!(zero.cmp(&positive), Ordering::Less);
    assert_eq!(zero.cmp(&negative), Ordering::Greater);
    assert_eq!(positive.cmp(&zero), Ordering::Greater);
    assert_eq!(negative.cmp(&zero), Ordering::Less);
    assert_eq!(negative.cmp(&positive), Ordering::Less);
    assert_eq!(negative.cmp(&parsed("-0.001")), Ordering::Greater);
}

#[test]
fn whole_numbers_that_fit_come_back_as_a_count() {
    assert_eq!(parsed("0").to_non_negative_usize(), Some(0));
    assert_eq!(parsed("1e3").to_non_negative_usize(), Some(1000));
    assert_eq!(parsed("12").to_non_negative_usize(), Some(12));
    assert_eq!(parsed("-1").to_non_negative_usize(), None);
    assert_eq!(parsed("1.5").to_non_negative_usize(), None);
    assert_eq!(parsed("1e999999").to_non_negative_usize(), None);
}

#[test]
fn a_lexeme_that_is_not_a_json_number_is_refused() {
    let limits = Limits::default();
    for lexeme in [
        "", "-", "+1", "01", "1.", ".5", "1e", "1e+", "1.2.3", "1 ", " 1", "nan", "0x1", "1e1e1",
    ] {
        assert_eq!(Number::parse(lexeme, &limits), Err(NumberError::Invalid), "{lexeme}");
    }
}

#[test]
fn a_lexeme_past_its_ceiling_is_refused_before_it_is_read() {
    let limits = Limits {
        max_lexeme_bytes: 4,
        ..Limits::default()
    };
    assert_eq!(Number::parse("12345", &limits), Err(NumberError::LimitExceeded));
    assert_eq!(
        Number::parse("1e2000000", &Limits::default()),
        Err(NumberError::LimitExceeded)
    );
    assert_eq!(
        Number::parse("1e-2000000", &Limits::default()),
        Err(NumberError::LimitExceeded)
    );
}

#[test]
fn a_json_integer_keeps_every_digit_it_arrived_with() {
    let limits = Limits::default();
    let value: Value = serde_json::from_str("9007199254740993").expect("valid JSON");
    assert_eq!(from_value(&value, &limits), Ok(Some(parsed("9007199254740993"))));
    let value: Value = serde_json::from_str("-12").expect("valid JSON");
    assert_eq!(from_value(&value, &limits), Ok(Some(parsed("-12"))));
}

#[test]
fn a_json_number_comes_back_with_the_digits_it_was_written_with() {
    let limits = Limits::default();
    let mut lexemes = vec!["1.5", "0.1", "-2.75e3", "1.0"];
    if preserves_lexemes() {
        lexemes.extend([
            "0.000000000000000000000000000001",
            "0.123456789012345678901234567890",
            "12345678901234567890123456789e-29",
        ]);
    }
    for json in lexemes {
        let value: Value = serde_json::from_str(json).expect("valid JSON");
        assert_eq!(from_value(&value, &limits), Ok(Some(parsed(json))), "{json}");
    }
}

#[test]
fn a_value_that_is_not_a_number_is_not_a_failure() {
    let limits = Limits::default();
    for json in ["\"7\"", "null", "true", "[]", "{}"] {
        let value: Value = serde_json::from_str(json).expect("valid JSON");
        assert_eq!(from_value(&value, &limits), Ok(None), "{json}");
    }
}
