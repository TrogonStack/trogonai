//! Inline Markdown rendering properties: any text renders under both themes,
//! with and without bold, without an error or a panic.

use trogonai_harness_text::markdown_inline::{Inline, LinkIds};
use trogonai_harness_text::theme::Theme;

pub fn check(data: &str) {
    for theme in [Theme::trogonai_dark(), Theme::trogonai_light()] {
        let mut links = LinkIds::new();
        let mut inline = Inline::new(theme, &mut links);
        let mut rendered = String::new();
        inline.write(data, &mut rendered).unwrap();
        inline.write_without_bold(data, &mut rendered).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("markdown_inline", |data: &String| check(data));
    }
}
