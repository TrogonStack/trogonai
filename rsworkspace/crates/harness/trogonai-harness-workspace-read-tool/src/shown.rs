//! The path a tool names back to the model.

/// The path a tool says it read or listed.
///
/// The host resolves the path, so the guest never learns the canonical one.
/// `./` segments and repeated separators are dropped so the common spellings
/// of one path are named the same way; anything else is shown as it was sent.
pub(crate) fn shown(path: &str) -> String {
    if path.starts_with('/') {
        return path.to_owned();
    }
    let shown = path
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect::<Vec<_>>()
        .join("/");
    if shown.is_empty() { ".".to_owned() } else { shown }
}

#[cfg(test)]
#[path = "shown_tests.rs"]
mod tests;
