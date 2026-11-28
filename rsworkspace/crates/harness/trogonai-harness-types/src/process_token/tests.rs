use super::{InvalidProcessInstanceTokenError, ProcessInstanceToken};

fn parse(text: &str) -> Result<ProcessInstanceToken, InvalidProcessInstanceTokenError> {
    text.parse()
}

const BOOT: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn each_platform_has_its_own_arity() {
    assert!(parse(&format!("linux:{BOOT}:9182734")).is_ok());
    assert!(parse(&format!("macos:{BOOT}:1700000000:123456")).is_ok());

    assert!(parse(&format!("linux:{BOOT}")).is_err());
    assert!(parse(&format!("linux:{BOOT}:1:2")).is_err());
    assert!(parse(&format!("macos:{BOOT}:1")).is_err());
    assert!(parse(&format!("macos:{BOOT}:1:2:3")).is_err());
    assert!(parse(&format!("windows:{BOOT}:1")).is_err());
}

#[test]
fn a_boot_identity_is_exactly_thirty_two_lowercase_hex_characters() {
    assert!(parse(&format!("linux:{}:1", &BOOT[..31])).is_err());
    assert!(parse(&format!("linux:{BOOT}f:1")).is_err());
    assert!(parse(&format!("linux:{}g:1", &BOOT[..31])).is_err());
    assert!(parse("linux:0123456789ABCDEF0123456789ABCDEF:1").is_err());
}

#[test]
fn a_start_time_has_exactly_one_spelling() {
    assert!(parse(&format!("linux:{BOOT}:0")).is_ok());
    assert!(parse(&format!("linux:{BOOT}:01")).is_err());
    assert!(parse(&format!("linux:{BOOT}:")).is_err());
    assert!(parse(&format!("linux:{BOOT}:1x")).is_err());
    assert!(parse(&format!("linux:{BOOT}:18446744073709551616")).is_err());
}

#[test]
fn nothing_a_terminal_could_act_on_survives_the_grammar() {
    assert!(parse("").is_err());
    assert!(parse(&"a".repeat(129)).is_err());
    assert!(parse(&format!("linux:{BOOT}:1\u{1b}")).is_err());
    assert!(parse(&format!("linux:{BOOT}:1 ")).is_err());
    assert!(parse(&format!("linux:{BOOT}:1\n")).is_err());
    assert!(parse(&format!("linux:{BOOT}:1\u{e9}")).is_err());
}

#[test]
fn a_reused_process_id_produces_a_different_token() {
    let first = parse(&format!("macos:{BOOT}:1700000000:1")).expect("a valid token");
    let second = parse(&format!("macos:{BOOT}:1700000900:1")).expect("a valid token");

    assert_ne!(first, second);
    assert_eq!(first, parse(first.as_str()).expect("a token reparses"));
}
