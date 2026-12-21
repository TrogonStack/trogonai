use super::MediaKey;
use crate::endpoint::Endpoint;
use crate::event::PlatformRef;

fn handle() -> PlatformRef {
    PlatformRef::new("AgACAgQAAx0-Ef_9").expect("valid")
}

/// The key is what an agent is handed to open the file with, so it reads back
/// as the key it was written as, and anything else is refused.
#[test]
fn a_media_key_names_the_account_and_handle_and_parses_back() {
    let endpoint = Endpoint::new("telegram", "mybot", "-1001234567890").expect("endpoint");
    let key = MediaKey::of(&endpoint, &handle());
    assert_eq!(key.to_string(), "telegram.mybot.AgACAgQAAx0-Ef_9");
    assert_eq!(MediaKey::parse(&key.to_string()).expect("parses"), key);
    assert_eq!(key.account().account(), "mybot");

    for bad in [
        "",
        "telegram.mybot",
        "telegram.mybot.a.b",
        "telegram..x",
        "telegram.my bot.x",
    ] {
        assert!(MediaKey::parse(bad).is_err(), "{bad:?} is not a media key");
    }
}

/// A Telegram `file_id` is issued per bot and only redeemable by the token that
/// received it, so two accounts that report the same handle mean two different
/// files. Keying readiness by the handle alone would let one account's record
/// answer for the other's, and point redemption at a credential that cannot
/// honor it. See ADR#0044.
#[test]
fn a_media_key_separates_two_accounts_that_report_the_same_handle() {
    let ours = Endpoint::new("telegram", "mybot", "77").expect("endpoint");
    let theirs = Endpoint::new("telegram", "otherbot", "77").expect("endpoint");
    assert_ne!(MediaKey::of(&ours, &handle()), MediaKey::of(&theirs, &handle()));

    // The peer is deliberately absent: one account holds one identity for a
    // file however many chats forward it.
    let elsewhere = Endpoint::new("telegram", "mybot", "-1001234567890").expect("endpoint");
    assert_eq!(MediaKey::of(&ours, &handle()), MediaKey::of(&elsewhere, &handle()));
}
