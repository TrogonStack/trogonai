//! Checks that a provider request repeats the one before it, so a prompt
//! cache that matches a token prefix keeps matching.
#![allow(dead_code, clippy::panic)]

use serde_json::Value;

/// The text an item carries: a tool output, or a message's content.
fn text(item: &Value) -> Option<&str> {
    item["output"].as_str().or(item["content"].as_str())
}

/// `item` without its text, so the rest can be compared whole.
fn without_text(item: &Value) -> Value {
    let mut item = item.clone();
    if let Some(fields) = item.as_object_mut() {
        fields.remove("output");
        fields.remove("content");
    }
    item
}

/// Asserts `later` repeats `earlier`: each of `fields` unchanged, and every
/// item of the `items` list unchanged except the last, which may only have
/// grown at the end of its text. Text appended to the last item still
/// matches a token-prefix cache.
pub fn assert_prefix_kept(earlier: &Value, later: &Value, items: &str, fields: &[&str], label: &str) {
    for field in fields {
        assert_eq!(earlier[*field], later[*field], "{label} changed `{field}`");
    }
    let (Some(earlier), Some(later)) = (earlier[items].as_array(), later[items].as_array()) else {
        panic!("{label}: both requests carry `{items}`");
    };
    let Some((last, kept)) = earlier.split_last() else {
        panic!("{label}: a request carries `{items}`");
    };
    let shared = kept.iter().zip(later).take_while(|(a, b)| a == b).count();
    assert_eq!(
        kept.len(),
        shared,
        "{label} changes item {shared}:\nbefore: {}\nafter: {}",
        kept[shared],
        later.get(shared).map(Value::to_string).unwrap_or_default()
    );
    let next = &later[kept.len()];
    let grown = next == last
        || (without_text(next) == without_text(last)
            && text(next)
                .zip(text(last))
                .is_some_and(|(next, last)| next.starts_with(last)));
    assert!(
        grown,
        "{label} changes its last earlier item:\nbefore: {last}\nafter: {next}"
    );
}
