use super::*;

#[test]
fn bytes_come_back_as_the_bytes_they_went_in_as() {
    for bytes in [
        b"".as_slice(),
        b"f",
        b"fo",
        b"foo",
        b"foob",
        b"fooba",
        b"foobar",
        &[0x00, 0xff, 0x80, 0x7f],
    ] {
        assert_eq!(decode(&encode(bytes)), Ok(bytes.to_vec()), "{bytes:?}");
    }
}

#[test]
fn the_encoding_is_the_standard_one() {
    assert_eq!(encode(b""), "");
    assert_eq!(encode(b"f"), "Zg==");
    assert_eq!(encode(b"fo"), "Zm8=");
    assert_eq!(encode(b"foo"), "Zm9v");
    assert_eq!(encode(b"foobar"), "Zm9vYmFy");
    assert_eq!(encode(&[0xfb, 0xff]), "+/8=");
}

#[test]
fn url_safe_no_pad_swaps_the_alphabet_and_drops_padding() {
    assert_eq!(encode_url_safe_no_pad(b""), "");
    assert_eq!(encode_url_safe_no_pad(b"f"), "Zg");
    assert_eq!(encode_url_safe_no_pad(b"fo"), "Zm8");
    assert_eq!(encode_url_safe_no_pad(b"foo"), "Zm9v");
    assert_eq!(encode_url_safe_no_pad(b"foob"), "Zm9vYg");
    assert_eq!(encode_url_safe_no_pad(&[0xfb, 0xff]), "-_8");
    assert_eq!(encode_url_safe_no_pad(&[0xfb, 0xff, 0xbf]), "-_-_");
    assert_eq!(encode_url_safe_no_pad(&[0; 9]), "AAAAAAAAAAAA");
    assert_eq!(encode_url_safe_no_pad(&[0; 16]), "AAAAAAAAAAAAAAAAAAAAAA");
}

#[test]
fn text_that_could_mean_two_things_is_not_read_as_either() {
    assert_eq!(decode("Zh=="), Err(NotBase64Error));
    assert_eq!(decode("Zm9="), Err(NotBase64Error));
}

#[test]
fn text_that_is_not_an_encoding_at_all_is_refused() {
    assert_eq!(decode("Zg="), Err(NotBase64Error));
    assert_eq!(decode("Zg"), Err(NotBase64Error));
    assert_eq!(decode("Zg=="), Ok(b"f".to_vec()));
    assert_eq!(decode("Z g="), Err(NotBase64Error));
    assert_eq!(decode("Zm9v\n"), Err(NotBase64Error));
    assert_eq!(decode("Zg==Zg=="), Err(NotBase64Error));
    assert_eq!(decode("Z-9v"), Err(NotBase64Error));
    assert_eq!(decode("===="), Err(NotBase64Error));
}
