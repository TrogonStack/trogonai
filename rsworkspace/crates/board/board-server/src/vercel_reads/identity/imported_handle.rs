use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

fn typable(value: &str) -> String {
    let mut output = String::new();
    let mut separator = false;
    for character in value
        .nfkd()
        .filter(|character| !is_combining_mark(*character))
        .flat_map(char::to_lowercase)
    {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
            output.push(character);
            separator = false;
        } else if !separator {
            output.push('-');
            separator = true;
        }
    }
    output.trim_matches(['-', '.', '_']).to_owned()
}

pub(super) fn imported_handle(principal: &str, handle: &str, fallback: &str) -> String {
    let normalized = typable(handle);
    let part = if normalized.is_empty() {
        typable(fallback)
    } else {
        normalized
    };
    let room = 128usize.saturating_sub(principal.chars().count() + 1);
    let part = if part.chars().count() > room {
        part.chars()
            .take(room.max(1))
            .collect::<String>()
            .trim_matches(['-', '.', '_'])
            .to_owned()
    } else {
        part
    };
    format!("{principal}/{part}")
}
