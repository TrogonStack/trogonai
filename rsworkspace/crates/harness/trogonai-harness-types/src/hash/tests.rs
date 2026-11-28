use super::*;

#[test]
fn an_empty_file_and_a_written_one_are_told_apart() {
    assert_ne!(ContentHash::of(b""), ContentHash::of(b"x"));
    assert_eq!(ContentHash::of(b""), ContentHash::of(b""));
}

#[test]
fn a_digest_reads_as_hex_so_it_can_be_compared_by_eye_in_a_log() {
    assert_eq!(
        ContentHash::of(b"").to_string(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[test]
fn a_digest_read_back_is_the_digest_that_was_written() {
    let digest = ContentHash::of(b"a file");
    assert_eq!(ContentHash::parse(&digest.to_string()), Some(digest));
}

#[test]
fn text_that_is_not_how_a_digest_is_written_is_not_a_digest() {
    let written = ContentHash::of(b"").to_string();
    assert_eq!(ContentHash::parse(&written.to_uppercase()), None);
    assert_eq!(ContentHash::parse(&written[..63]), None);
    assert_eq!(ContentHash::parse(&format!("{written}0")), None);
    assert_eq!(ContentHash::parse(&format!("zz{}", &written[2..])), None);
}
