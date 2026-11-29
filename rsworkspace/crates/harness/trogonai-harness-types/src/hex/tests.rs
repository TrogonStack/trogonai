use super::{decode, decode_array, encode};

#[test]
fn every_byte_becomes_two_lowercase_digits() {
    assert_eq!(encode(&[]), "");
    assert_eq!(encode(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
}

#[test]
fn decoding_reads_back_what_encoding_wrote() {
    let bytes: Vec<u8> = (0..=u8::MAX).collect();
    assert_eq!(decode(&encode(&bytes)), Some(bytes));
    assert_eq!(decode(""), Some(Vec::new()));
}

#[test]
fn decoding_accepts_either_case() {
    assert_eq!(decode("000fA5ff"), Some(vec![0x00, 0x0f, 0xa5, 0xff]));
    assert_eq!(decode("ABCDEF"), decode("abcdef"));
}

#[test]
fn an_odd_number_of_digits_is_refused() {
    assert_eq!(decode("a"), None);
    assert_eq!(decode("abc"), None);
}

#[test]
fn anything_that_is_not_a_digit_is_refused() {
    for text in ["0g", "+f", "-1", " 1", "0x", "\u{e9}", "g0"] {
        assert_eq!(decode(text), None, "{text:?}");
    }
}

#[test]
fn an_array_is_read_only_from_exactly_its_length() {
    assert_eq!(decode_array::<2>("0fA5"), Some([0x0f, 0xa5]));
    assert_eq!(decode_array::<2>("0f"), None);
    assert_eq!(decode_array::<2>("0fa5ff"), None);
    assert_eq!(decode_array::<2>("0fa"), None);
    assert_eq!(decode_array::<2>("0fa5f"), None);
    assert_eq!(decode_array::<2>("0fzz"), None);
    assert_eq!(decode_array::<0>(""), Some([]));
}
