use std::collections::BTreeMap;

pub(super) fn valid_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

pub(super) fn query(expression: &str) -> Option<String> {
    let args = words(expression)?;
    let mut args = args.iter().map(String::as_str).peekable();
    let mut values = BTreeMap::new();
    let mut labels = Vec::new();
    let mut channel = None;
    let mut positionals = false;
    while let Some(arg) = args.next() {
        if !positionals && arg == "--" {
            positionals = true;
            continue;
        }
        if positionals || !arg.starts_with('-') || arg == "-" {
            if channel.replace(arg).is_some() {
                return None;
            }
            continue;
        }
        let option = arg.strip_prefix("--")?;
        let (name, inline) = option
            .split_once('=')
            .map_or((option, None), |(name, value)| (name, Some(value)));
        if name == "all" && inline.is_none() {
            values.insert("all", "true");
            continue;
        }
        if !matches!(name, "re" | "by" | "mentions" | "label" | "source" | "text") {
            return None;
        }
        let value = match inline {
            Some(value) => value,
            None if name == "mentions" => {
                let value = *args.peek()?;
                if value.starts_with('-') || !value.contains('@') {
                    return None;
                }
                args.next()?
            }
            None => {
                let value = args.next()?;
                if value.starts_with('-') && value != "-" {
                    return None;
                }
                value
            }
        };
        if name == "label" {
            labels.push(value);
        } else if !value.is_empty() {
            let (key, value) = match name {
                "re" => ("re", value.strip_prefix('#').unwrap_or(value)),
                "by" | "mentions" => (name, value.strip_prefix('@').unwrap_or(value)),
                "source" => ("from", value),
                _ => (name, value),
            };
            values.insert(key, value);
        } else {
            values.remove(name);
        }
    }
    if let Some(path) = channel.filter(|channel| !channel.is_empty()) {
        values.insert("channel", path);
    }
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in values
        .into_iter()
        .chain(labels.into_iter().map(|label| ("label", label)))
    {
        query.append_pair(key, value);
    }
    Some(query.finish())
}

fn words(expression: &str) -> Option<Vec<String>> {
    let mut chars = expression.chars().peekable();
    let mut words = Vec::new();
    let mut current = None::<String>;
    let mut quote = None;
    while let Some(ch) = chars.next() {
        match quote {
            Some(open) if ch == open => quote = None,
            Some(open) => {
                let ch = if open == '"' && ch == '\\' {
                    chars.next().unwrap_or(ch)
                } else {
                    ch
                };
                current.get_or_insert_with(String::new).push(ch);
            }
            None if ch.is_whitespace() => {
                if let Some(word) = current.take() {
                    words.push(word);
                }
            }
            None if matches!(ch, '\'' | '"') => {
                quote = Some(ch);
                current.get_or_insert_with(String::new);
            }
            None => {
                let ch = if ch == '\\' { chars.next().unwrap_or(ch) } else { ch };
                current.get_or_insert_with(String::new).push(ch);
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    words.extend(current);
    Some(words)
}
