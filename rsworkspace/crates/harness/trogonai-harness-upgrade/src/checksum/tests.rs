use super::*;

const DIGEST: [u8; 32] = [
    0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45,
    0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef,
];
const DIGEST_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn a_checksum_line_names_the_digest_and_not_the_file_it_describes() {
    let checksum = Checksum::parse(&format!("{DIGEST_HEX}  trogonai-macos-aarch64.tar.gz\n")).expect("a whole digest");

    assert_eq!(checksum.as_str(), DIGEST_HEX);
    assert!(checksum.matches(&DIGEST));
}

#[test]
fn a_document_that_is_only_a_digest_is_still_a_digest() {
    let checksum = Checksum::parse(&format!("  {DIGEST_HEX}\r\n")).expect("a whole digest");

    assert_eq!(checksum.as_str(), DIGEST_HEX);
}

#[test]
fn a_digest_longer_than_a_digest_is_read_up_to_where_one_ends() {
    let checksum = Checksum::parse(&format!("{DIGEST_HEX}0123")).expect("the leading whole digest");

    assert_eq!(checksum.as_str(), DIGEST_HEX);
}

#[test]
fn nothing_short_of_a_whole_digest_is_accepted() {
    for raw in ["", "   ", "0123456789abcdef", "0123456789abcdef  trogonai.tar.gz"] {
        assert!(Checksum::parse(raw).is_none(), "should have refused {raw:?}");
    }
}

#[test]
fn text_that_is_not_a_digest_is_not_read_as_one() {
    let not_hex = "z".repeat(DIGEST_HEX_LEN);

    assert!(Checksum::parse(&not_hex).is_none());
}

#[test]
fn a_digest_that_is_not_the_one_published_does_not_match() {
    let checksum = Checksum::parse(DIGEST_HEX).expect("a whole digest");
    let mut other = DIGEST;
    other[31] = 0xee;

    assert!(!checksum.matches(&other));
}
