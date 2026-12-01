use super::*;

#[test]
fn any_foreground_color_restores_after_a_row_reset() {
    let mut state = SgrState::new();
    state.apply(b"\x1b[38;5;204m");
    assert_eq!(state.opens(), "\x1b[38;5;204m");

    state.apply(b"\x1b[1;38;2;255;0;0m");
    assert!(state.is_bold());
    assert_eq!(state.opens(), "\x1b[1m\x1b[1;38;2;255;0;0m");

    state.apply(b"\x1b[39m");
    assert!(state.is_bold());
    assert_eq!(state.opens(), "\x1b[1m");
}

#[test]
fn color_parameters_are_not_read_as_attributes() {
    let mut state = SgrState::new();
    state.apply(b"\x1b[38;2;1;3;4m");
    assert_eq!(state.opens(), "\x1b[38;2;1;3;4m");
    state.apply(b"\x1b[39m");
    assert!(!state.is_active());

    state.apply(b"\x1b[48;5;9m");
    assert!(!state.is_active());
}

#[test]
fn basic_foreground_colors_are_tracked() {
    let mut state = SgrState::new();
    state.apply(b"\x1b[1;31m");
    assert_eq!(state.opens(), "\x1b[1m\x1b[1;31m");
    state.apply(b"\x1b[0m");
    state.apply(b"\x1b[92m");
    assert_eq!(state.opens(), "\x1b[92m");
}

#[test]
fn inline_code_reopens_with_the_theme_active_at_restore_time() {
    let previous = theme::current();
    theme::activate(theme::Theme::trogonai_dark());
    let mut state = SgrState::new();
    state.apply(theme::current().inline_code_open.as_bytes());
    theme::activate(theme::Theme::trogonai_light());
    assert_eq!(
        state.opens(),
        theme::Theme::trogonai_light().inline_code_open.to_string()
    );
    theme::activate(previous);
}

#[test]
fn link_color_is_tracked_and_reopens_with_the_theme_active_at_restore_time() {
    let previous = theme::current();
    theme::activate(theme::Theme::trogonai_dark());
    let mut state = SgrState::new();
    state.apply(b"\x1b[4m");
    state.apply(theme::Theme::trogonai_dark().link_style.as_bytes());
    assert_eq!(state.opens(), "\x1b[4m\x1b[38;5;75m");
    theme::activate(theme::Theme::trogonai_light());
    assert_eq!(state.opens(), "\x1b[4m\x1b[38;5;25m");
    state.apply(b"\x1b[39m");
    state.apply(b"\x1b[24m");
    theme::activate(previous);
    assert!(!state.is_active());
}

#[test]
fn an_open_longer_than_the_tracker_keeps_the_previous_color() {
    let mut state = SgrState::new();
    state.apply(b"\x1b[38;5;204m");
    state.apply(b"\x1b[38;2;255;255;255;1;1;1;1;1m");
    assert_eq!(state.opens(), "\x1b[1m\x1b[38;5;204m");
}
