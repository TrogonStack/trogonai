use buffa::EnumValue;
use serde_json::{Value, json};
use trogonai_proto::rex::v1::key_stroke::Key;
use trogonai_proto::rex::v1::{KeyAction, KeyStroke, Modifiers, NamedKey};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyLoweringError {
    #[error("key has neither a named key nor a character")]
    MissingKey,
    #[error("named key is unspecified")]
    UnknownNamedKey,
    #[error("character must be one printable US-layout ASCII character")]
    UnsupportedCharacter,
    #[error("key action is unspecified or unsupported")]
    UnsupportedAction,
    #[error("key at index {index}: {source}")]
    AtIndex {
        index: usize,
        #[source]
        source: Box<KeyLoweringError>,
    },
}

pub fn lower_key_stroke(key: &KeyStroke) -> Result<Value, KeyLoweringError> {
    let (rex_key, unshifted_codepoint) = match key.key.as_ref().ok_or(KeyLoweringError::MissingKey)? {
        Key::Named(named) => lower_named_key(*named)?,
        Key::Character(character) => lower_character(character)?,
    };
    let action = match key.action.as_ref() {
        None => "press",
        Some(EnumValue::Known(KeyAction::PRESS | KeyAction::PRESS_RELEASE)) => "press",
        Some(EnumValue::Known(KeyAction::RELEASE)) => "release",
        Some(EnumValue::Known(KeyAction::REPEAT)) => "repeat",
        Some(EnumValue::Known(_) | EnumValue::Unknown(_)) => {
            return Err(KeyLoweringError::UnsupportedAction);
        }
    };

    Ok(json!({
        "key": rex_key,
        "mods": lower_modifiers(key.mods.as_option()),
        "consumed_mods": "",
        "text": "",
        "unshifted_codepoint": unshifted_codepoint,
        "composing": false,
        "action": action,
    }))
}

pub fn lower_key_strokes(keys: &[KeyStroke]) -> Result<Vec<Value>, KeyLoweringError> {
    keys.iter()
        .enumerate()
        .map(|(index, key)| {
            lower_key_stroke(key).map_err(|source| KeyLoweringError::AtIndex {
                index,
                source: Box::new(source),
            })
        })
        .collect()
}

pub fn lower_block_event(session_id: &str, block_id: &str, key: &KeyStroke) -> Result<Value, KeyLoweringError> {
    Ok(json!({
        "session_id": session_id,
        "block_id": block_id,
        "event": {
            "type": "key",
            "payload": lower_key_stroke(key)?,
        }
    }))
}

fn lower_named_key(named: EnumValue<NamedKey>) -> Result<(String, u32), KeyLoweringError> {
    let named = named.as_known().ok_or(KeyLoweringError::UnknownNamedKey)?;
    let key = match named {
        NamedKey::KEY_ENTER => ("enter".to_owned(), 0),
        NamedKey::KEY_ESCAPE => ("escape".to_owned(), 0),
        NamedKey::KEY_TAB => ("tab".to_owned(), 9),
        NamedKey::KEY_BACKSPACE => ("backspace".to_owned(), 0),
        NamedKey::KEY_ARROW_UP => ("arrow_up".to_owned(), 0),
        NamedKey::KEY_ARROW_DOWN => ("arrow_down".to_owned(), 0),
        NamedKey::KEY_ARROW_LEFT => ("arrow_left".to_owned(), 0),
        NamedKey::KEY_ARROW_RIGHT => ("arrow_right".to_owned(), 0),
        NamedKey::KEY_HOME => ("home".to_owned(), 0),
        NamedKey::KEY_END => ("end".to_owned(), 0),
        NamedKey::KEY_PAGE_UP => ("page_up".to_owned(), 0),
        NamedKey::KEY_PAGE_DOWN => ("page_down".to_owned(), 0),
        NamedKey::KEY_F1 => ("f1".to_owned(), 0),
        NamedKey::KEY_F2 => ("f2".to_owned(), 0),
        NamedKey::KEY_F3 => ("f3".to_owned(), 0),
        NamedKey::KEY_F4 => ("f4".to_owned(), 0),
        NamedKey::KEY_F5 => ("f5".to_owned(), 0),
        NamedKey::KEY_F6 => ("f6".to_owned(), 0),
        NamedKey::KEY_F7 => ("f7".to_owned(), 0),
        NamedKey::KEY_F8 => ("f8".to_owned(), 0),
        NamedKey::KEY_F9 => ("f9".to_owned(), 0),
        NamedKey::KEY_F10 => ("f10".to_owned(), 0),
        NamedKey::KEY_F11 => ("f11".to_owned(), 0),
        NamedKey::KEY_F12 => ("f12".to_owned(), 0),
        NamedKey::NAMED_KEY_UNSPECIFIED => return Err(KeyLoweringError::UnknownNamedKey),
    };
    Ok(key)
}

fn lower_character(character: &str) -> Result<(String, u32), KeyLoweringError> {
    let mut chars = character.chars();
    let ch = chars.next().ok_or(KeyLoweringError::UnsupportedCharacter)?;
    if chars.next().is_some() || !ch.is_ascii() || ch.is_ascii_control() || ch.is_ascii_uppercase() {
        return Err(KeyLoweringError::UnsupportedCharacter);
    }

    let codepoint = u32::from(ch);
    let key = match ch {
        'a'..='z' => format!("key_{ch}"),
        '0'..='9' => format!("digit_{ch}"),
        ' ' => "space".to_owned(),
        '`' => "backquote".to_owned(),
        '-' => "minus".to_owned(),
        '=' => "equal".to_owned(),
        '[' => "bracket_left".to_owned(),
        ']' => "bracket_right".to_owned(),
        '\\' => "backslash".to_owned(),
        ';' => "semicolon".to_owned(),
        '\'' => "quote".to_owned(),
        ',' => "comma".to_owned(),
        '.' => "period".to_owned(),
        '/' => "slash".to_owned(),
        _ => return Err(KeyLoweringError::UnsupportedCharacter),
    };
    Ok((key, codepoint))
}

fn lower_modifiers(modifiers: Option<&Modifiers>) -> String {
    let Some(modifiers) = modifiers else {
        return String::new();
    };
    let mut names = Vec::with_capacity(4);
    if modifiers.shift.unwrap_or(false) {
        names.push("shift");
    }
    if modifiers.ctrl.unwrap_or(false) {
        names.push("ctrl");
    }
    if modifiers.alt.unwrap_or(false) {
        names.push("alt");
    }
    if modifiers.super_.unwrap_or(false) {
        names.push("super");
    }
    names.join("+")
}
