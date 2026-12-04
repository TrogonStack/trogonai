//! Subscription accounts must be usable before a login can reach storage.

use trogonai_harness_auth::chatgpt_oauth::extract_account_id;
use trogonai_harness_text::base64::encode_url_safe_no_pad;

fn token(account: &str) -> String {
    let payload = serde_json::json!({
        "https://api.openai.com/auth": {"chatgpt_account_id": account},
        "exp": 2_000_000_000,
    });
    format!(
        "e30.{}.signature",
        encode_url_safe_no_pad(&serde_json::to_vec(&payload).unwrap())
    )
}

#[test]
fn subscription_login_rejects_accounts_that_cannot_be_sent_on_the_wire() {
    for account in [
        String::new(),
        "account\r\nheader: injected".into(),
        "account id".into(),
        "a\0b".into(),
        "a".repeat(1025),
        "帳戶".into(),
    ] {
        assert!(
            extract_account_id(&token(&account)).is_err(),
            "unusable account was accepted"
        );
    }
}

#[test]
fn subscription_login_preserves_supported_account_identifiers() {
    for account in ["rust-acct-123".to_owned(), "a".repeat(1024)] {
        assert_eq!(extract_account_id(&token(&account)).unwrap(), account);
    }
}
