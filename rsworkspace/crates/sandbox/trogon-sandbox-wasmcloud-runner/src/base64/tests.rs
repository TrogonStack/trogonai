use super::encode;

#[test]
fn rfc4648_vectors() {
    assert_eq!(encode(b""), "");
    assert_eq!(encode(b"f"), "Zg==");
    assert_eq!(encode(b"fo"), "Zm8=");
    assert_eq!(encode(b"foo"), "Zm9v");
    assert_eq!(encode(b"foob"), "Zm9vYg==");
    assert_eq!(encode(b"fooba"), "Zm9vYmE=");
    assert_eq!(encode(b"foobar"), "Zm9vYmFy");
}

#[test]
fn uses_the_whole_alphabet_and_all_byte_values() {
    assert_eq!(encode(&[0xfb, 0xff, 0xbf]), "+/+/");
    let all: Vec<u8> = (0..=255).collect();
    let encoded = encode(&all);
    assert_eq!(encoded.len(), 344);
    assert!(encoded.ends_with("/w=="));
}

#[test]
fn length_is_always_a_multiple_of_four() {
    for len in 0..40 {
        let data = vec![0xa5; len];
        assert_eq!(encode(&data).len() % 4, 0);
    }
}
