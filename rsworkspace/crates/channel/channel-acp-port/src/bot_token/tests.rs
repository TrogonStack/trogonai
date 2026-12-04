use super::{BlankBotTokenError, BotToken};

#[test]
fn a_blank_token_is_refused_and_a_padded_one_trimmed() {
    for blank in ["", "   ", "\n"] {
        assert!(matches!(BotToken::new(blank), Err(BlankBotTokenError)), "{blank:?}");
    }
    assert_eq!(
        BotToken::new("  secret-token\n").expect("token").as_str(),
        "secret-token"
    );
}

#[test]
fn a_bot_token_does_not_print_itself() {
    let token = BotToken::new("secret-token").expect("token");
    let rendered = format!("{token:?}");
    assert!(
        !rendered.contains("secret-token"),
        "token leaked into Debug: {rendered}"
    );
}
