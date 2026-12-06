use super::*;

#[test]
fn a_label_becomes_an_osc_title_sequence() {
    let version = env!("CARGO_PKG_VERSION");
    let label = format!("v{version} | trogonai");
    let sequence = terminal_title_sequence(&label);
    assert_eq!(sequence, format!("\x1b]2;trogonai-agent {label}\x07").into_bytes());
}

#[test]
fn hostile_labels_are_sanitized_and_bounded() {
    let mut hostile = String::from("safe\x07\x1b]2;owned");
    hostile.push('\u{009b}');
    hostile.push_str(&"é".repeat(80));
    let sequence = terminal_title_sequence(&hostile);

    assert!(sequence.len() <= TERMINAL_TITLE_OSC_PREFIX.len() + TERMINAL_TITLE_MAX_CONTENT_BYTES + 1);
    assert!(sequence.starts_with(b"\x1b]2;trogonai-agent safe]2;owned"));
    assert!(sequence.ends_with(b"...\x07"));
    assert_eq!(sequence.iter().filter(|byte| **byte == 0x07).count(), 1);
    let body = std::str::from_utf8(&sequence[TERMINAL_TITLE_OSC_PREFIX.len()..]).expect("utf-8");
    assert!(!body.contains('\x1b'));
    assert!(!body.contains('\u{009b}'));
}

#[test]
fn clear_restores_the_empty_terminal_title() {
    assert_eq!(CLEAR_TITLE, b"\x1b]2;\x07");
}

#[test]
fn set_model_uses_the_same_framing_as_an_arbitrary_label() {
    let model = ModelId::new("rust/provider-model").expect("valid model");
    assert_eq!(
        terminal_title_sequence(model.as_str()),
        terminal_title_sequence("rust/provider-model")
    );
}
