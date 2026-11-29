use super::*;

#[test]
fn builtin_selects_the_variant_matching_the_light_flag() {
    assert_eq!(builtin(false).name, "trogonai-dark");
    assert_eq!(builtin(true).name, "trogonai-light");
    assert!(!builtin(false).light);
    assert!(builtin(true).light);
}

#[test]
fn activate_switches_the_current_theme() {
    let previous = current();
    activate(Theme::trogonai_light());
    assert_eq!(current().name, "trogonai-light");
    activate(Theme::trogonai_dark());
    assert_eq!(current().name, "trogonai-dark");
    activate(previous);
}

#[test]
fn parse_hex_color_accepts_vscode_forms() {
    assert_eq!(parse_hex_color("#fff").unwrap().rgb, Rgb::new(0xff, 0xff, 0xff));
    assert_eq!(parse_hex_color("#82D2CE").unwrap().rgb, Rgb::new(0x82, 0xd2, 0xce));
    assert_eq!(parse_hex_color("#F0F0F026").unwrap().alpha, 0x26);
    assert!(parse_hex_color("fff").is_none());
}

#[test]
fn closing_for_resets_exactly_what_the_open_set() {
    assert_eq!(closing_for(&Theme::trogonai_dark().hint_style), "\x1b[39m");
    assert_eq!(closing_for(&Theme::trogonai_dark().tag_style), "\x1b[39m\x1b[22m");
    assert_eq!(
        closing_for(&Theme::trogonai_dark().approval_button_active_style),
        "\x1b[39m\x1b[49m\x1b[22m"
    );
}

#[test]
fn builtin_themes_pin_the_historical_tool_output_palette_bytes() {
    let trogonai_light = Theme::trogonai_light();
    assert_eq!(trogonai_light.tool_stdout_style.as_ref(), "\x1b[38;5;245m");
    assert_eq!(trogonai_light.tool_stderr_style.as_ref(), "\x1b[38;5;252m");
    let trogonai_dark = Theme::trogonai_dark();
    assert_eq!(trogonai_dark.tool_stdout_style.as_ref(), "\x1b[38;5;245m");
    assert_eq!(trogonai_dark.tool_stderr_style.as_ref(), "\x1b[38;5;252m");
}

#[test]
fn classify_value_maps_configured_theme_values() {
    assert!(classify_value("").is_none());
    assert_eq!(classify_value("light"), Some(ThemeChoice::PinLight));
    assert_eq!(classify_value("Dark"), Some(ThemeChoice::PinDark));
    assert_eq!(
        classify_value("cursor-dark"),
        Some(ThemeChoice::Custom("cursor-dark".to_owned()))
    );
}

#[test]
fn theme_source_copies_the_configured_name_and_pin_for_live_re_resolution() {
    set_source(None, false);
    assert!(source_name().is_none());
    assert!(!variant_pinned());

    set_source(Some("cursor-dark"), false);
    assert_eq!(source_name().as_deref(), Some("cursor-dark"));
    assert!(!variant_pinned());

    set_source(None, true);
    assert!(source_name().is_none());
    assert!(variant_pinned());

    let too_long = "x".repeat(MAX_THEME_SOURCE_NAME_BYTES + 1);
    set_source(Some(&too_long), false);
    assert!(source_name().is_none());
    set_source(None, false);
}

#[test]
fn parse_resolves_a_native_theme_overlay() {
    let doc = r##"{
          "name": "test-native",
          "colors": {
            "divider": "#ff0000",
            "approval_button_active": { "fg": "#191c22", "bg": "#81a1c1", "bold": true },
            "diff_added_marker": "#30a46c"
          },
          "syntax": { "keyword": "#82d2ce", "comment": { "fg": "#6a9955", "italic": true } }
        }"##;
    let theme = parse(doc, ParseOptions::default()).expect("theme");
    assert_eq!(theme.name, "test-native");
    assert_eq!(theme.divider_style.as_ref(), "\x1b[38;2;255;0;0m");
    assert_eq!(theme.syntax.keyword_style.as_ref(), "\x1b[38;2;130;210;206m");
    assert_eq!(theme.hint_style, Theme::trogonai_dark().hint_style);
}

#[test]
fn native_theme_can_disable_syntax_highlighting() {
    let disabled =
        parse(r#"{"name":"plain","syntax":false}"#, ParseOptions::default()).expect("boolean syntax setting");
    assert!(!disabled.syntax.enabled);
    assert_eq!(
        disabled.syntax.keyword_style,
        Theme::trogonai_dark().syntax.keyword_style
    );

    assert!(matches!(
        parse(r#"{"syntax":3}"#, ParseOptions::default()),
        Err(ParseError::InvalidTheme)
    ));
}

#[test]
fn parse_maps_the_link_color_and_split_syntax_scopes() {
    let truecolor = ParseOptions { truecolor: true };
    let vscode_doc = r##"{
          "type": "dark",
          "colors": { "textLink.foreground": "#58A6FF" },
          "tokenColors": [
            { "scope": "keyword", "settings": { "foreground": "#82D2CE" } },
            { "scope": "entity.name.function", "settings": { "foreground": "#D2A8FF" } },
            { "scope": "variable.other", "settings": { "foreground": "#FFA657" } },
            { "scope": "keyword.operator", "settings": { "foreground": "#FF7B72" } }
          ]
        }"##;
    let vscode = parse(vscode_doc, truecolor).expect("vscode theme");
    assert_eq!(vscode.link_style.as_ref(), "\x1b[38;2;88;166;255m");
    assert_eq!(vscode.syntax.function_style.as_ref(), "\x1b[38;2;210;168;255m");
    assert_eq!(vscode.syntax.variable_style.as_ref(), "\x1b[38;2;255;166;87m");
    assert_eq!(vscode.syntax.operator_style.as_ref(), "\x1b[38;2;255;123;114m");
    assert_eq!(vscode.syntax.keyword_style.as_ref(), "\x1b[38;2;130;210;206m");

    let native = parse(
            r##"{ "colors": { "link": "#58A6FF" }, "syntax": { "function": "#D2A8FF", "variable": "#FFA657", "operator": "#FF7B72" } }"##,
            truecolor,
        )
        .expect("native theme");
    assert_eq!(native.link_style.as_ref(), "\x1b[38;2;88;166;255m");
    assert_eq!(native.syntax.function_style.as_ref(), "\x1b[38;2;210;168;255m");
    assert_eq!(native.syntax.variable_style.as_ref(), "\x1b[38;2;255;166;87m");
    assert_eq!(native.syntax.operator_style.as_ref(), "\x1b[38;2;255;123;114m");

    let no_link = parse(r#"{ "type": "dark", "colors": {} }"#, truecolor).expect("theme");
    assert_eq!(no_link.link_style, Theme::trogonai_dark().link_style);
}

#[test]
fn builtin_themes_pin_the_link_bytes_and_split_slots_default_to_keyword() {
    assert_eq!(Theme::trogonai_dark().link_style.as_ref(), "\x1b[38;5;75m");
    assert_eq!(Theme::trogonai_light().link_style.as_ref(), "\x1b[38;5;25m");
    for theme in [Theme::trogonai_dark(), Theme::trogonai_light()] {
        let syntax = &theme.syntax;
        for slot in [&syntax.function_style, &syntax.variable_style, &syntax.operator_style] {
            assert_eq!(slot, &syntax.keyword_style);
        }
    }
}
