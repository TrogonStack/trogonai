use super::*;
use crate::config::ReplyToMode;

// ── UserRateLimiter ───────────────────────────────────────────────────────

#[test]
fn rate_limiter_disabled_when_zero() {
    let rl = UserRateLimiter::new(0);
    for _ in 0..100 {
        assert!(rl.check_and_record("U1"), "limit=0 should always allow");
    }
}

#[test]
fn rate_limiter_allows_within_limit() {
    let rl = UserRateLimiter::new(3);
    assert!(rl.check_and_record("U1"));
    assert!(rl.check_and_record("U1"));
    assert!(rl.check_and_record("U1"));
}

#[test]
fn rate_limiter_blocks_when_over_limit() {
    let rl = UserRateLimiter::new(3);
    assert!(rl.check_and_record("U1"));
    assert!(rl.check_and_record("U1"));
    assert!(rl.check_and_record("U1"));
    assert!(!rl.check_and_record("U1"), "4th call should be blocked");
}

#[test]
fn rate_limiter_different_users_independent() {
    let rl = UserRateLimiter::new(2);
    assert!(rl.check_and_record("A"));
    assert!(rl.check_and_record("A"));
    // A is now at limit.
    assert!(!rl.check_and_record("A"), "A should be blocked");
    // B should still be allowed.
    assert!(rl.check_and_record("B"), "B should be unaffected by A's limit");
    assert!(rl.check_and_record("B"), "B's 2nd call should be allowed");
    assert!(!rl.check_and_record("B"), "B's 3rd call should be blocked");
}

// ── derive_session_key_for_event ──────────────────────────────────────────

#[test]
fn session_key_dm_with_user() {
    assert_eq!(
        derive_session_key_for_event("D123", Some("U1"), None),
        Some("slack:dm:U1".to_string())
    );
}

#[test]
fn session_key_dm_without_user_returns_none() {
    assert_eq!(derive_session_key_for_event("D123", None, None), None);
}

#[test]
fn session_key_group_no_thread() {
    assert_eq!(
        derive_session_key_for_event("G123", Some("U1"), None),
        Some("slack:group:G123".to_string())
    );
}

#[test]
fn session_key_group_with_thread() {
    assert_eq!(
        derive_session_key_for_event("G123", None, Some("1.0")),
        Some("slack:group:G123:thread:1.0".to_string())
    );
}

#[test]
fn session_key_channel_no_thread() {
    assert_eq!(
        derive_session_key_for_event("C123", None, None),
        Some("slack:channel:C123".to_string())
    );
}

#[test]
fn session_key_channel_with_thread() {
    assert_eq!(
        derive_session_key_for_event("C123", None, Some("9.0")),
        Some("slack:channel:C123:thread:9.0".to_string())
    );
}

// ── resolve_reply_thread_ts ───────────────────────────────────────────────

#[test]
fn reply_to_off_returns_none() {
    assert_eq!(resolve_reply_thread_ts(&ReplyToMode::Off, "1.0", Some("2.0")), None);
}

#[test]
fn reply_to_first_uses_incoming_thread_ts() {
    assert_eq!(
        resolve_reply_thread_ts(&ReplyToMode::First, "1.0", Some("2.0")),
        Some("2.0".to_string())
    );
}

#[test]
fn reply_to_first_falls_back_to_message_ts() {
    assert_eq!(
        resolve_reply_thread_ts(&ReplyToMode::First, "1.0", None),
        Some("1.0".to_string())
    );
}

#[test]
fn reply_to_all_always_uses_message_ts() {
    assert_eq!(
        resolve_reply_thread_ts(&ReplyToMode::All, "1.0", Some("2.0")),
        Some("1.0".to_string())
    );
    assert_eq!(
        resolve_reply_thread_ts(&ReplyToMode::All, "1.0", None),
        Some("1.0".to_string())
    );
}

// ── build_message_content ─────────────────────────────────────────────────

fn make_attachment(text: Option<&str>, fallback: Option<&str>) -> SlackAttachment {
    SlackAttachment {
        text: text.map(str::to_string),
        fallback: fallback.map(str::to_string),
        pretext: None,
        author_name: None,
        from_url: None,
        image_url: None,
        thumb_url: None,
        channel_id: None,
        channel_name: None,
        ts: None,
        files: vec![],
    }
}

#[test]
fn no_files_returns_text_unchanged() {
    assert_eq!(build_message_content("hello", &[], &[]), "hello");
}

#[test]
fn files_appended_to_content() {
    let files = vec![SlackFile {
        id: Some("F1".into()),
        name: Some("photo.png".into()),
        mimetype: Some("image/png".into()),
        url_private: None,
        url_private_download: None,
        size: None,
        content: None,
        base64_content: None,
    }];
    let result = build_message_content("look at this", &files, &[]);
    assert!(result.starts_with("look at this"));
    assert!(result.contains("photo.png"));
    assert!(result.contains("image/png"));
}

#[test]
fn files_with_unknown_fields_use_fallback() {
    let files = vec![SlackFile {
        id: None,
        name: None,
        mimetype: None,
        url_private: None,
        url_private_download: None,
        size: None,
        content: None,
        base64_content: None,
    }];
    let result = build_message_content("hi", &files, &[]);
    assert!(result.contains("unknown"));
    assert!(result.contains("unknown type"));
}

#[test]
fn attachments_with_text_are_included() {
    let attachments = vec![make_attachment(Some("This is the attachment text"), None)];
    let result = build_message_content("msg", &[], &attachments);
    assert!(result.contains("[Attachments:"));
    assert!(result.contains("- This is the attachment text"));
}

#[test]
fn attachments_with_fallback_only_are_included() {
    let attachments = vec![make_attachment(None, Some("fallback text here"))];
    let result = build_message_content("msg", &[], &attachments);
    assert!(result.contains("[Attachments:"));
    assert!(result.contains("- fallback text here"));
}

#[test]
fn attachments_with_text_prefer_text_over_fallback() {
    let attachments = vec![make_attachment(Some("primary text"), Some("fallback text"))];
    let result = build_message_content("msg", &[], &attachments);
    assert!(result.contains("- primary text"));
    assert!(!result.contains("fallback text"));
}

#[test]
fn attachments_with_neither_text_nor_fallback_are_skipped() {
    let attachments = vec![make_attachment(None, None)];
    let result = build_message_content("msg", &[], &attachments);
    assert!(!result.contains("[Attachments:"));
    assert_eq!(result, "msg");
}

#[test]
fn empty_attachments_vec_appends_no_block() {
    let result = build_message_content("hello", &[], &[]);
    assert!(!result.contains("[Attachments:"));
    assert_eq!(result, "hello");
}

#[test]
fn mix_of_files_and_attachments() {
    let files = vec![SlackFile {
        id: Some("F2".into()),
        name: Some("doc.txt".into()),
        mimetype: Some("text/plain".into()),
        url_private: None,
        url_private_download: None,
        size: None,
        content: Some("file contents".into()),
        base64_content: None,
    }];
    let attachments = vec![make_attachment(Some("attachment body"), None)];
    let result = build_message_content("base text", &files, &attachments);
    assert!(result.starts_with("base text"));
    assert!(result.contains("[Attached files:"));
    assert!(result.contains("doc.txt"));
    assert!(result.contains("file contents"));
    assert!(result.contains("[Attachments:"));
    assert!(result.contains("- attachment body"));
    // Files block must come before Attachments block.
    let files_pos = result.find("[Attached files:").unwrap();
    let attachments_pos = result.find("[Attachments:").unwrap();
    assert!(files_pos < attachments_pos);
}

// ── generate_pairing_code ─────────────────────────────────────────────────

#[test]
fn pairing_code_is_six_chars() {
    let code = generate_pairing_code("U1");
    assert_eq!(code.len(), 6);
}

#[test]
fn pairing_code_chars_are_uppercase_alphanumeric() {
    let code = generate_pairing_code("U123");
    assert!(
        code.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()),
        "unexpected character in code: {code}"
    );
}

#[test]
fn pairing_code_different_users_produce_different_codes() {
    let a = generate_pairing_code("U_alice");
    let b = generate_pairing_code("U_bob");
    // Two different users must not share the same deterministic code.
    assert_ne!(a, b);
}

#[test]
fn pairing_code_is_stable_for_same_input_within_same_ns() {
    // The code includes a nanosecond timestamp so it changes over time —
    // we just verify it returns a 6-character uppercase string consistently.
    let code = generate_pairing_code("U_test");
    assert_eq!(code.len(), 6);
    assert!(code.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()));
}

// ── build_slash_menu_blocks ───────────────────────────────────────────────

fn make_slash_options(n: usize) -> Vec<crate::config::SlashCommandOption> {
    (0..n)
        .map(|i| crate::config::SlashCommandOption {
            label: format!("Option {i}"),
            payload: format!("payload_{i}"),
        })
        .collect()
}

#[test]
fn slash_menu_with_few_options_renders_buttons() {
    let options = make_slash_options(3);
    let json = build_slash_menu_blocks(&options);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    let block = &parsed[0];
    assert_eq!(block["type"], "actions");
    let elements = block["elements"].as_array().unwrap();
    assert_eq!(elements.len(), 3);
    assert_eq!(elements[0]["type"], "button");
}

#[test]
fn slash_menu_with_exactly_five_options_renders_buttons() {
    let options = make_slash_options(5);
    let json = build_slash_menu_blocks(&options);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    let elements = parsed[0]["elements"].as_array().unwrap();
    assert_eq!(elements[0]["type"], "button");
}

#[test]
fn slash_menu_with_six_options_renders_static_select() {
    let options = make_slash_options(6);
    let json = build_slash_menu_blocks(&options);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    let elements = parsed[0]["elements"].as_array().unwrap();
    assert_eq!(elements[0]["type"], "static_select");
}

#[test]
fn slash_menu_buttons_have_correct_labels_and_values() {
    let options = make_slash_options(2);
    let json = build_slash_menu_blocks(&options);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    let elements = parsed[0]["elements"].as_array().unwrap();
    assert_eq!(elements[0]["text"]["text"], "Option 0");
    assert_eq!(elements[0]["value"], "payload_0");
    assert_eq!(elements[1]["text"]["text"], "Option 1");
    assert_eq!(elements[1]["value"], "payload_1");
}

#[test]
fn slash_menu_select_contains_all_options() {
    let options = make_slash_options(7);
    let json = build_slash_menu_blocks(&options);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    let elements = parsed[0]["elements"].as_array().unwrap();
    let select_options = elements[0]["options"].as_array().unwrap();
    assert_eq!(select_options.len(), 7);
    assert_eq!(select_options[0]["text"]["text"], "Option 0");
    assert_eq!(select_options[6]["text"]["text"], "Option 6");
}

#[test]
fn slash_menu_buttons_have_sequential_action_ids() {
    let options = make_slash_options(3);
    let json = build_slash_menu_blocks(&options);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    let elements = parsed[0]["elements"].as_array().unwrap();
    assert_eq!(elements[0]["action_id"], "slash_option_0");
    assert_eq!(elements[1]["action_id"], "slash_option_1");
    assert_eq!(elements[2]["action_id"], "slash_option_2");
}

#[test]
fn slash_menu_select_has_correct_action_id() {
    let options = make_slash_options(6);
    let json = build_slash_menu_blocks(&options);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    let elements = parsed[0]["elements"].as_array().unwrap();
    assert_eq!(elements[0]["action_id"], "slash_option_select");
}

// ── passes_dm_policy ─────────────────────────────────────────────────────

#[test]
fn dm_policy_disabled_blocks_direct() {
    assert!(!passes_dm_policy(&DmPolicy::Disabled, &SessionType::Direct));
}

#[test]
fn dm_policy_disabled_allows_channel() {
    assert!(passes_dm_policy(&DmPolicy::Disabled, &SessionType::Channel));
}

#[test]
fn dm_policy_disabled_allows_group() {
    assert!(passes_dm_policy(&DmPolicy::Disabled, &SessionType::Group));
}

#[test]
fn dm_policy_open_allows_direct() {
    assert!(passes_dm_policy(&DmPolicy::Open, &SessionType::Direct));
}

#[test]
fn dm_policy_pairing_allows_direct() {
    // The pairing check is async (KV lookup); the pure policy gate just allows it.
    assert!(passes_dm_policy(&DmPolicy::Pairing, &SessionType::Direct));
}

// ── passes_channel_allowlist ──────────────────────────────────────────────

#[test]
fn channel_allowlist_empty_always_passes() {
    assert!(passes_channel_allowlist(&[], &SessionType::Channel, "C1"));
    assert!(passes_channel_allowlist(&[], &SessionType::Group, "G1"));
}

#[test]
fn channel_allowlist_dm_bypasses_check() {
    let list = vec!["C2".to_string()];
    assert!(passes_channel_allowlist(&list, &SessionType::Direct, "D999"));
}

#[test]
fn channel_allowlist_allows_matching_channel() {
    let list = vec!["C1".to_string(), "C2".to_string()];
    assert!(passes_channel_allowlist(&list, &SessionType::Channel, "C1"));
    assert!(passes_channel_allowlist(&list, &SessionType::Channel, "C2"));
}

#[test]
fn channel_allowlist_blocks_unlisted_channel() {
    let list = vec!["C1".to_string()];
    assert!(!passes_channel_allowlist(&list, &SessionType::Channel, "C999"));
}

// ── passes_group_dm_allowlist ─────────────────────────────────────────────

#[test]
fn group_dm_allowlist_non_group_always_passes() {
    let set: std::collections::HashSet<String> = ["G1".to_string()].into();
    assert!(passes_group_dm_allowlist(Some(&set), &SessionType::Channel, "C1"));
    assert!(passes_group_dm_allowlist(Some(&set), &SessionType::Direct, "D1"));
}

#[test]
fn group_dm_allowlist_none_allows_all_groups() {
    assert!(passes_group_dm_allowlist(None, &SessionType::Group, "G999"));
}

#[test]
fn group_dm_allowlist_allows_listed_group() {
    let set: std::collections::HashSet<String> = ["G1".to_string(), "G2".to_string()].into();
    assert!(passes_group_dm_allowlist(Some(&set), &SessionType::Group, "G1"));
    assert!(passes_group_dm_allowlist(Some(&set), &SessionType::Group, "G2"));
}

#[test]
fn group_dm_allowlist_blocks_unlisted_group() {
    let set: std::collections::HashSet<String> = ["G1".to_string()].into();
    assert!(!passes_group_dm_allowlist(Some(&set), &SessionType::Group, "G999"));
}

// ── passes_user_blocklist ─────────────────────────────────────────────────

#[test]
fn user_blocklist_empty_allows_all() {
    assert!(passes_user_blocklist(&[], "U1"));
}

#[test]
fn user_blocklist_blocks_listed_user() {
    let list = vec!["U1".to_string(), "U2".to_string()];
    assert!(!passes_user_blocklist(&list, "U1"));
    assert!(!passes_user_blocklist(&list, "U2"));
}

#[test]
fn user_blocklist_allows_unlisted_user() {
    let list = vec!["U1".to_string()];
    assert!(passes_user_blocklist(&list, "U999"));
}

// ── passes_user_allowlist ─────────────────────────────────────────────────

#[test]
fn user_allowlist_empty_allows_all() {
    assert!(passes_user_allowlist(&[], "U1"));
    assert!(passes_user_allowlist(&[], "anyone"));
}

#[test]
fn user_allowlist_allows_listed_user() {
    let list = vec!["U1".to_string(), "U2".to_string()];
    assert!(passes_user_allowlist(&list, "U1"));
    assert!(passes_user_allowlist(&list, "U2"));
}

#[test]
fn user_allowlist_blocks_unlisted_user() {
    let list = vec!["U1".to_string()];
    assert!(!passes_user_allowlist(&list, "U999"));
}

// ── passes_per_channel_user_allowlist ─────────────────────────────────────

#[test]
fn per_channel_user_allowlist_no_entry_allows_all() {
    let map: HashMap<String, Vec<String>> = HashMap::new();
    assert!(passes_per_channel_user_allowlist(&map, "C1", "U1"));
}

#[test]
fn per_channel_user_allowlist_allows_listed_user() {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    map.insert("C1".to_string(), vec!["U1".to_string(), "U2".to_string()]);
    assert!(passes_per_channel_user_allowlist(&map, "C1", "U1"));
    assert!(passes_per_channel_user_allowlist(&map, "C1", "U2"));
}

#[test]
fn per_channel_user_allowlist_blocks_unlisted_user() {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    map.insert("C1".to_string(), vec!["U1".to_string()]);
    assert!(!passes_per_channel_user_allowlist(&map, "C1", "U999"));
}

#[test]
fn per_channel_user_allowlist_other_channel_unaffected() {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    map.insert("C1".to_string(), vec!["U1".to_string()]);
    // C2 has no entry → allow everyone in C2.
    assert!(passes_per_channel_user_allowlist(&map, "C2", "U999"));
}

// ── passes_require_mention ────────────────────────────────────────────────

#[test]
fn require_mention_false_always_passes() {
    assert!(passes_require_mention(
        false,
        &SessionType::Channel,
        Some("UBOT"),
        "hello"
    ));
    assert!(passes_require_mention(false, &SessionType::Channel, None, "hello"));
}

#[test]
fn require_mention_dm_bypasses_check() {
    assert!(passes_require_mention(
        true,
        &SessionType::Direct,
        Some("UBOT"),
        "hello"
    ));
}

#[test]
fn require_mention_with_mention_passes() {
    assert!(passes_require_mention(
        true,
        &SessionType::Channel,
        Some("UBOT"),
        "hey <@UBOT> help me",
    ));
}

#[test]
fn require_mention_without_mention_blocked() {
    assert!(!passes_require_mention(
        true,
        &SessionType::Channel,
        Some("UBOT"),
        "hello everyone",
    ));
}

#[test]
fn require_mention_no_bot_user_id_blocks() {
    // If require_mention=true but bot_user_id unknown, can't detect mention → block.
    assert!(!passes_require_mention(
        true,
        &SessionType::Channel,
        None,
        "hello <@anyone>"
    ));
}

#[test]
fn require_mention_group_requires_mention() {
    assert!(!passes_require_mention(
        true,
        &SessionType::Group,
        Some("UBOT"),
        "plain text"
    ));
    assert!(passes_require_mention(
        true,
        &SessionType::Group,
        Some("UBOT"),
        "<@UBOT> hi"
    ));
}

// ── compute_session_key_chain ─────────────────────────────────────────────

#[test]
fn session_key_chain_passthrough_channel() {
    let key = compute_session_key_chain("slack:channel:C1", &SessionType::Channel, None, None, false, false);
    assert_eq!(key, "slack:channel:C1");
}

#[test]
fn session_key_chain_dm_no_transforms() {
    let key = compute_session_key_chain("slack:dm:U1", &SessionType::Direct, None, None, false, false);
    assert_eq!(key, "slack:dm:U1");
}

#[test]
fn session_key_chain_dm_pair_channel_override() {
    let key = compute_session_key_chain(
        "slack:dm:U1",
        &SessionType::Direct,
        None,
        Some("C_PAIRED"),
        false,
        false,
    );
    assert_eq!(key, "slack:channel:C_PAIRED");
}

#[test]
fn session_key_chain_dm_pair_does_not_affect_channel_session() {
    // dm_pair_channel only applies to DMs
    let key = compute_session_key_chain(
        "slack:channel:C1",
        &SessionType::Channel,
        None,
        Some("C_PAIRED"),
        false,
        false,
    );
    assert_eq!(key, "slack:channel:C1");
}

#[test]
fn session_key_chain_history_scope_parent_strips_thread_suffix() {
    let key = compute_session_key_chain(
        "slack:channel:C1:thread:1.0",
        &SessionType::Channel,
        Some("1.0"),
        None,
        true,
        false,
    );
    assert_eq!(key, "slack:channel:C1");
}

#[test]
fn session_key_chain_history_scope_parent_no_thread_ts_no_change() {
    let key = compute_session_key_chain(
        "slack:channel:C1:thread:1.0",
        &SessionType::Channel,
        None, // thread_ts absent → no strip
        None,
        true,
        false,
    );
    assert_eq!(key, "slack:channel:C1:thread:1.0");
}

#[test]
fn session_key_chain_history_scope_parent_false_no_change() {
    let key = compute_session_key_chain(
        "slack:channel:C1:thread:1.0",
        &SessionType::Channel,
        Some("1.0"),
        None,
        false, // disabled
        false,
    );
    assert_eq!(key, "slack:channel:C1:thread:1.0");
}

#[test]
fn session_key_chain_dm_scope_main_collapses_dms() {
    let key = compute_session_key_chain("slack:dm:U1", &SessionType::Direct, None, None, false, true);
    assert_eq!(key, "slack:dm:main");
}

#[test]
fn session_key_chain_dm_scope_main_does_not_affect_channel() {
    let key = compute_session_key_chain(
        "slack:channel:C1",
        &SessionType::Channel,
        None,
        None,
        false,
        true, // dm_scope_main only applies to DMs
    );
    assert_eq!(key, "slack:channel:C1");
}

#[test]
fn session_key_chain_all_transforms_dm() {
    // dm_pair_channel is applied first, then history_scope_parent, then dm_scope_main.
    // dm_pair makes it a channel key → dm_scope_main won't trigger (not Direct after).
    // But the type is still Direct, so dm_scope_main checks session_type.
    let key = compute_session_key_chain(
        "slack:dm:U1",
        &SessionType::Direct,
        None,
        Some("C_PAIRED"),
        false,
        true, // dm_scope_main — but session_type is Direct, so this wins?
    );
    // After dm_pair: "slack:channel:C_PAIRED"
    // history_scope_parent: no :thread: in key and thread_ts=None → no change
    // dm_scope_main: session_type == Direct → "slack:dm:main"
    assert_eq!(key, "slack:dm:main");
}

// ── extract_reply_target ──────────────────────────────────────────────────

#[test]
fn reply_target_current_directive() {
    let (text, ts) = extract_reply_target("hello [[reply_to_current]]", "1234.0");
    assert_eq!(text, "hello");
    assert_eq!(ts, Some("1234.0".to_string()));
}

#[test]
fn reply_target_specific_ts() {
    let (text, ts) = extract_reply_target("hi [[reply_to:9999.1]]", "1234.0");
    assert_eq!(text, "hi");
    assert_eq!(ts, Some("9999.1".to_string()));
}

#[test]
fn reply_target_none_when_no_directive() {
    let (text, ts) = extract_reply_target("hello world", "1234.0");
    assert_eq!(text, "hello world");
    assert_eq!(ts, None);
}
