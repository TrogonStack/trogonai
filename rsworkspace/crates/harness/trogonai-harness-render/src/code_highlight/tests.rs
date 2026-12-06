use super::{DiffMarkers, Theme, count, highlight, highlight_diff, highlight_with_base, strip_ansi};
use crate::code_highlight_languages::resolve;
use trogonai_harness_text::theme::{self, Theme as SharedTheme};

#[test]
fn supported_source_gains_balanced_colors_without_changing_code_bytes() {
    let source = b"const value = \"const\"; // return\n";
    let styled = highlight(source, resolve(b"zig").expect("zig profile"), Theme::Dark);

    assert_eq!(strip_ansi(&styled), source);
    assert!(
        styled
            .windows(b"\x1b[38;5;".len())
            .any(|window| window == b"\x1b[38;5;")
    );
    assert_eq!(count(&styled, b"\x1b[38;5;"), count(&styled, b"\x1b[39m"));
    assert!(
        styled
            .windows(b"\x1b[38;5;252mconst".len())
            .any(|window| window == b"\x1b[38;5;252mconst")
    );
    assert_eq!(count(&styled, b"\x1b[38;5;252mconst"), 1);
    assert!(
        styled
            .windows(b"\x1b[38;5;250m\"const\"\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;250m\"const\"\x1b[39m")
    );
    assert!(
        !styled
            .windows(b"\x1b[38;5;252mreturn".len())
            .any(|window| window == b"\x1b[38;5;252mreturn")
    );
}

#[test]
fn light_theme_uses_a_readable_syntax_palette_without_changing_code_bytes() {
    let source = b"const value = \"ready\"; // comment\n";
    let styled = highlight(source, resolve(b"zig").expect("zig profile"), Theme::Light);

    assert_eq!(strip_ansi(&styled), source);
    assert!(
        styled
            .windows(b"\x1b[38;5;238mconst\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;238mconst\x1b[39m")
    );
    assert!(
        styled
            .windows(b"\x1b[38;5;241m\"ready\"\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;241m\"ready\"\x1b[39m")
    );
    assert!(
        styled
            .windows(b"\x1b[38;5;243m// comment\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;243m// comment\x1b[39m")
    );
    assert_eq!(count(&styled, b"\x1b[38;5;"), count(&styled, b"\x1b[39m"));
}

#[test]
fn themed_attribute_slots_close_fully_without_bleeding_into_later_text() {
    let previous = theme::current();
    theme::activate(previous.clone());

    let mut custom = SharedTheme::trogonai_dark();
    custom.syntax.comment_style = "\x1b[3;38;2;106;153;85m".into();
    custom.syntax.keyword_style = "\x1b[1;38;2;130;210;206m".into();
    theme::activate(custom);

    let styled = highlight(
        b"const x = 1; // note\n",
        resolve(b"zig").expect("zig profile"),
        Theme::Dark,
    );

    assert!(
        styled
            .windows(b"\x1b[3;38;2;106;153;85m// note\x1b[39m\x1b[23m".len())
            .any(|window| window == b"\x1b[3;38;2;106;153;85m// note\x1b[39m\x1b[23m")
    );
    assert!(
        styled
            .windows(b"\x1b[1;38;2;130;210;206mconst\x1b[39m\x1b[22m".len())
            .any(|window| window == b"\x1b[1;38;2;130;210;206mconst\x1b[39m\x1b[22m")
    );
    assert!(!styled.ends_with(b"\x1b[3;38;2;106;153;85m"));
}

#[test]
fn split_slots_let_themes_color_commands_variables_and_operators_apart() {
    let previous = theme::current();
    let mut themed = SharedTheme::trogonai_dark();
    themed.syntax.function_style = "\x1b[38;5;201m".into();
    themed.syntax.variable_style = "\x1b[38;5;202m".into();
    themed.syntax.operator_style = "\x1b[38;5;203m".into();
    themed.syntax.keyword_style = "\x1b[38;5;204m".into();
    theme::activate(themed);

    let styled = highlight(
        b"while true; do echo $HOME \"~$USER\" ~/x $(pwd) | head -2; done",
        resolve(b"sh").expect("sh profile"),
        Theme::Dark,
    );
    theme::activate(previous);

    let contains = |needle: &[u8]| styled.windows(needle.len()).any(|window| window == needle);
    assert!(contains(b"\x1b[38;5;204mwhile\x1b[39m"));
    assert!(contains(b"\x1b[38;5;204mdo\x1b[39m"));
    assert!(contains(b"\x1b[38;5;201mtrue\x1b[39m"));
    assert!(contains(b"\x1b[38;5;201mecho\x1b[39m"));
    assert!(contains(b"\x1b[38;5;201mpwd\x1b[39m"));
    assert!(contains(b"\x1b[38;5;202m$HOME\x1b[39m"));
    assert!(contains(b"\x1b[38;5;202m$USER\x1b[39m"));
    assert!(contains(b"\x1b[38;5;202m~\x1b[39m"));
    assert!(contains(b"\x1b[38;5;203m$(\x1b[39m"));
    assert!(contains(b"\x1b[38;5;203m|\x1b[39m"));
}

#[test]
fn default_themes_render_split_slots_with_the_keyword_bytes() {
    let previous = theme::current();
    theme::activate(SharedTheme::trogonai_dark());
    let styled = highlight(b"echo $HOME | wc", resolve(b"sh").expect("sh profile"), Theme::Dark);
    theme::activate(previous);
    assert_eq!(
        styled,
        b"\x1b[38;5;252mecho\x1b[39m \x1b[38;5;252m$HOME\x1b[39m \x1b[38;5;252m|\x1b[39m \x1b[38;5;252mwc\x1b[39m"
    );
}

#[test]
fn diff_lines_paint_with_the_caller_marker_colors_and_keep_every_byte() {
    let previous = theme::current();
    theme::activate(SharedTheme::trogonai_dark());
    let patch: &[u8] =
        b"diff --git a/f b/f\nindex 111..222 100644\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n-old line\n+new line\n context";
    let markers = DiffMarkers {
        added: b"\x1b[38;5;71m",
        removed: b"\x1b[38;5;167m",
    };
    let styled = highlight_diff(patch, Theme::Dark, markers);
    let mut disabled = SharedTheme::trogonai_dark();
    disabled.syntax.enabled = false;
    theme::activate(disabled);
    let plain = highlight_diff(patch, Theme::Dark, markers);
    theme::activate(previous);

    assert_eq!(
        styled,
        b"\x1b[38;5;245mdiff --git a/f b/f\x1b[39m\n\
              \x1b[38;5;245mindex 111..222 100644\x1b[39m\n\
              \x1b[38;5;245m--- a/f\x1b[39m\n\
              \x1b[38;5;245m+++ b/f\x1b[39m\n\
              \x1b[38;5;252m@@ -1,2 +1,2 @@\x1b[39m\n\
              \x1b[38;5;167m-old line\x1b[39m\n\
              \x1b[38;5;71m+new line\x1b[39m\n context"
    );
    assert_eq!(plain, patch);
}

#[test]
fn text_blocks_stay_byte_identical_and_markdown_colors_inline_code() {
    let previous = theme::current();
    theme::activate(SharedTheme::trogonai_dark());
    let prose: &[u8] = b"plain prose with 42 numbers, \"quotes\", $HOME and # no comment";
    let text = highlight(prose, resolve(b"text").expect("text profile"), Theme::Dark);
    let markdown = highlight(
        b"run `trogonai-agent upgrade` in 2 steps <!-- note -->",
        resolve(b"md").expect("markdown profile"),
        Theme::Dark,
    );
    let make = highlight(
        b"out: $(SRC) ${CC}",
        resolve(b"makefile").expect("make profile"),
        Theme::Dark,
    );
    theme::activate(previous);

    assert_eq!(text, prose);
    assert_eq!(
        markdown,
        b"run \x1b[38;5;250m`trogonai-agent upgrade`\x1b[39m in 2 steps \x1b[38;5;245m<!-- note -->\x1b[39m"
    );
    assert!(
        make.windows(b"\x1b[38;5;252m${CC}\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;252m${CC}\x1b[39m")
    );
}

#[test]
fn every_registered_profile_highlights_representative_source() {
    let cases = [
        ("zig", b"pub fn main() void { return; }".as_slice()),
        ("ts", b"const ready = true;".as_slice()),
        ("json", br#"{"ready": true}"#.as_slice()),
        ("sh", b"if true; then echo \"ready\"; fi".as_slice()),
        ("python", b"def ready(): return True".as_slice()),
        ("yaml", b"ready: true # comment".as_slice()),
        ("toml", b"ready = true # comment".as_slice()),
        ("sql", b"SELECT id FROM users".as_slice()),
        ("dockerfile", b"FROM alpine:3.20".as_slice()),
        ("rust", b"fn main() { let ready = true; }".as_slice()),
        ("go", b"package main\nfunc main() {}".as_slice()),
        ("c", b"int main(void) { return 0; }".as_slice()),
        ("cpp", b"class Ready { public: bool value = true; };".as_slice()),
        ("csharp", b"public class Ready { }".as_slice()),
        ("java", b"public class Ready { }".as_slice()),
        ("kotlin", b"fun ready(): Boolean = true".as_slice()),
        ("php", b"<?php function ready() { return true; }".as_slice()),
        ("ruby", b"def ready\n  true\nend".as_slice()),
        ("swift", b"func ready() -> Bool { true }".as_slice()),
        ("powershell", b"Function Ready { return $true }".as_slice()),
        ("lua", b"local ready = true".as_slice()),
        ("html", b"<main class=\"ready\"></main>".as_slice()),
        ("xml", br#"<?xml version="1.0"?>"#.as_slice()),
        ("css", b".ready { color: red; }".as_slice()),
        ("hcl", b"resource \"ready\" \"main\" {}".as_slice()),
    ];

    for (label, source) in cases {
        let styled = highlight(source, resolve(label.as_bytes()).expect("profile"), Theme::Dark);
        assert_eq!(strip_ansi(&styled), source);
        assert!(
            styled
                .windows(b"\x1b[38;5;".len())
                .any(|window| window == b"\x1b[38;5;")
        );
    }
}

#[test]
fn profiles_use_configured_block_comments_and_case_insensitive_keywords() {
    let css = highlight(b"/* comment */", resolve(b"css").expect("css profile"), Theme::Dark);
    let sql = highlight(
        b"SELECT id FROM users",
        resolve(b"sql").expect("sql profile"),
        Theme::Dark,
    );
    let html = highlight(b"<!-- note -->", resolve(b"html").expect("html profile"), Theme::Dark);

    assert!(
        css.windows(b"\x1b[38;5;245m/* comment */\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;245m/* comment */\x1b[39m")
    );
    assert!(
        sql.windows(b"\x1b[38;5;252mSELECT\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;252mSELECT\x1b[39m")
    );
    assert!(
        html.windows(b"\x1b[38;5;245m<!-- note -->\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;245m<!-- note -->\x1b[39m")
    );
}

#[test]
fn shell_operators_variables_and_name_segments_are_classified() {
    let source = b"cd build-20260918 && echo $HOME | head -80 2>/dev/null";
    let styled = highlight(source, resolve(b"sh").expect("shell profile"), Theme::Dark);
    assert_eq!(strip_ansi(&styled), source);
    for token in [
        b"\x1b[38;5;252m&&\x1b[39m".as_slice(),
        b"\x1b[38;5;252m$HOME\x1b[39m",
        b"\x1b[38;5;252m|\x1b[39m",
        b"\x1b[38;5;252mhead\x1b[39m",
    ] {
        assert!(
            styled.windows(token.len()).any(|window| window == token),
            "missing token {token:?}"
        );
    }
    assert!(
        styled
            .windows(b"build-20260918".len())
            .any(|window| window == b"build-20260918")
    );
    assert!(styled.windows(b"/dev/null".len()).any(|window| window == b"/dev/null"));
    assert!(
        styled
            .windows(b"\x1b[38;5;250m-80\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;250m-80\x1b[39m")
    );
}

#[test]
fn shell_dash_flags_color_as_units_only_at_word_boundaries() {
    let styled = highlight(
        b"tail -8 --json && cat - < in",
        resolve(b"sh").expect("shell profile"),
        Theme::Dark,
    );

    for token in [
        b"\x1b[38;5;250m-8\x1b[39m".as_slice(),
        b"\x1b[38;5;250m--json\x1b[39m",
        b"\x1b[38;5;252mcat\x1b[39m - \x1b[38;5;252m<\x1b[39m in",
    ] {
        assert!(
            styled.windows(token.len()).any(|window| window == token),
            "missing token {token:?}"
        );
    }

    let zig = highlight(b"a - b", resolve(b"zig").expect("Zig profile"), Theme::Dark);
    assert_eq!(zig, b"a - b");
}

fn shell(source: &[u8]) -> Vec<u8> {
    let styled = highlight(source, resolve(b"sh").expect("shell profile"), Theme::Dark);
    assert_eq!(strip_ansi(&styled), source);
    styled
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

#[test]
fn command_position_colors_any_command_word_and_only_command_words() {
    let styled = shell(b"gh run list | xargs echo > out.txt");
    assert!(contains(&styled, b"\x1b[38;5;252mgh\x1b[39m"));
    assert!(contains(&styled, b"\x1b[38;5;252mxargs\x1b[39m"));
    assert!(contains(&styled, b" echo \x1b[38;5;252m>\x1b[39m out.txt"));

    let chain = shell(b"if cd /x; then echo hi; fi");
    for word in ["if", "cd", "then", "echo", "fi"] {
        let wrapped = format!("\x1b[38;5;252m{word}\x1b[39m");
        assert!(contains(&chain, wrapped.as_bytes()), "missing {word}");
    }
}

#[test]
fn bare_number_arguments_stay_plain_but_redirect_descriptors_color() {
    let styled = shell(b"sleep 5; exit 7 2>&1");
    assert!(contains(&styled, b" 5\x1b[38;5;252m;"));
    assert!(contains(&styled, b" 7 "));
    assert!(contains(&styled, b"\x1b[38;5;250m2\x1b[39m"));
    assert!(contains(&styled, b"\x1b[38;5;250m1\x1b[39m"));
}

#[test]
fn braced_variables_tildes_globs_and_substitution_parse_like_the_grammar() {
    let styled = shell(b"cp ${SRC}/*.log ~/out && echo $(date +%F)");
    for token in [
        b"\x1b[38;5;252m${SRC}\x1b[39m".as_slice(),
        b"\x1b[38;5;252m*\x1b[39m",
        b"\x1b[38;5;252m~\x1b[39m/out",
        b"\x1b[38;5;252m$(\x1b[39m",
        b"\x1b[38;5;252mdate\x1b[39m",
    ] {
        assert!(contains(&styled, token), "missing token {token:?}");
    }

    let ticks = shell(b"echo `uname -s`");
    assert!(contains(&ticks, b"`\x1b[38;5;252muname\x1b[39m"));
    assert!(contains(&ticks, b"\x1b[38;5;250m-s\x1b[39m"));
}

#[test]
fn double_quotes_interpolate_variables_inside_the_string_color() {
    let styled = shell(b"echo \"hi $USER from ${HOME}\"");
    assert!(contains(&styled, b"\x1b[38;5;250m\"hi \x1b[39m"));
    assert!(contains(&styled, b"\x1b[38;5;252m$USER\x1b[39m"));
    assert!(contains(&styled, b"\x1b[38;5;252m${HOME}\x1b[39m"));

    let single = shell(b"echo '$USER'");
    assert!(contains(&single, b"\x1b[38;5;250m'$USER'\x1b[39m"));

    let unterminated = shell(b"echo \"$HOME");
    assert!(contains(&unterminated, b"\x1b[38;5;252m$HOME\x1b[39m"));
}

#[test]
fn disabled_syntax_keeps_only_the_requested_base_style() {
    let previous = theme::current();
    let mut disabled = previous.clone();
    disabled.syntax.enabled = false;
    theme::activate(disabled);

    let styled = highlight_with_base(
        b"echo '$HOME' 42",
        resolve(b"sh").expect("shell profile"),
        Theme::Dark,
        Some(b"<base>"),
    );

    theme::activate(previous);
    assert_eq!(styled, b"<base>echo '$HOME' 42");
}

#[test]
fn highlighting_preserves_malformed_utf8_and_processing_boundaries() {
    let source = b"const \xff = 1_000.5; /* const */ \"// 2\" // return\n";
    let styled = highlight(source, resolve(b"ts").expect("TypeScript profile"), Theme::Dark);

    assert_eq!(strip_ansi(&styled), source);
    assert!(
        styled
            .windows(b"\x1b[38;5;252mconst\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;252mconst\x1b[39m")
    );
    assert!(
        styled
            .windows(b"\x1b[38;5;250m1_000.5\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;250m1_000.5\x1b[39m")
    );
    assert!(
        styled
            .windows(b"\x1b[38;5;245m/* const */\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;245m/* const */\x1b[39m")
    );
    assert!(
        styled
            .windows(b"\x1b[38;5;250m\"// 2\"\x1b[39m".len())
            .any(|window| window == b"\x1b[38;5;250m\"// 2\"\x1b[39m")
    );
}
