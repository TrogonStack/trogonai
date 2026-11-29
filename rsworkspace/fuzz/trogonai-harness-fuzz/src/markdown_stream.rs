//! Streaming Markdown properties: pushing text one character at a time renders
//! the same as pushing it whole, and a table parses after a reset.

use trogonai_harness_text::markdown_stream::MarkdownProcessor;
use trogonai_harness_text::theme::Theme;

pub fn check(data: &str) {
    for theme in [Theme::trogonai_dark(), Theme::trogonai_light()] {
        let mut whole = MarkdownProcessor::new(theme.clone());
        let mut expected = String::new();
        whole.push(data, &mut expected).unwrap();
        whole.flush(&mut expected).unwrap();

        let mut split = MarkdownProcessor::new(theme);
        let mut actual = String::new();
        for (start, character) in data.char_indices() {
            split
                .push(&data[start..start + character.len_utf8()], &mut actual)
                .unwrap();
        }
        split.flush(&mut actual).unwrap();
        assert_eq!(actual, expected);
        split.reset();
        split.parse_table(data).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("markdown_stream", |data: &String| check(data));
    }
}
