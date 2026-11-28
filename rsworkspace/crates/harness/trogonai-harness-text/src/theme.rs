//! Built-in color themes plus theme.json loading.

use serde_json::Value;
use std::cell::RefCell;
use std::fmt::Write as _;
use std::ops::{Deref, DerefMut};
use thiserror::Error;

/// Owned ANSI style escape that coerces to `&str` at formatting call sites.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Style(String);

impl Style {
    /// Creates a style escape from static or owned text.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl From<String> for Style {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for Style {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<Style> for String {
    fn from(value: Style) -> Self {
        value.0
    }
}

impl From<&Style> for String {
    fn from(value: &Style) -> Self {
        value.0.clone()
    }
}

impl AsRef<str> for Style {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Deref for Style {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Style {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl std::fmt::Display for Style {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Eight-bit-per-channel RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb {
    /// Red channel.
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
}

impl Rgb {
    /// Creates an RGB triple.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// Syntax-highlighting palette slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxPalette {
    /// Whether syntax token colors are applied.
    pub enabled: bool,
    /// Style for keywords.
    pub keyword_style: Style,
    /// Style for string literals.
    pub string_style: Style,
    /// Style for numeric literals.
    pub number_style: Style,
    /// Style for comments.
    pub comment_style: Style,
    /// Style for command words, the grammar's function scope.
    pub function_style: Style,
    /// Style for `$VAR`, `${VAR}`, and `~` references.
    pub variable_style: Style,
    /// Style for `&&`, `|`, redirects, and glob stars.
    pub operator_style: Style,
}

/// A complete terminal theme with every styled slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    /// Theme name.
    pub name: String,
    /// Whether this theme targets a light terminal background.
    pub light: bool,
    /// Style for dividers.
    pub divider_style: Style,
    /// Style for secondary hints.
    pub hint_style: Style,
    /// Style for status-line text.
    pub statusline_style: Style,
    /// Style for product tags.
    pub tag_style: Style,
    /// Style for subtitles.
    pub subtitle_style: Style,
    /// Style for system-notice labels.
    pub system_notice_label_style: Style,
    /// Style for system-notice text.
    pub system_notice_text_style: Style,
    /// Style for muted text.
    pub dim_style: Style,
    /// Style for warnings.
    pub warning_style: Style,
    /// Style for successful outcomes.
    pub green_style: Style,
    /// Style for failed outcomes.
    pub red_style: Style,
    /// Style for added diff text.
    pub diff_added_style: Style,
    /// Style for removed diff text.
    pub diff_removed_style: Style,
    /// Added-line marker when truecolor is available.
    pub diff_added_marker_truecolor: Style,
    /// Removed-line marker when truecolor is available.
    pub diff_removed_marker_truecolor: Style,
    /// Added-line marker on 256-color terminals.
    pub diff_added_marker_fallback: Style,
    /// Removed-line marker on 256-color terminals.
    pub diff_removed_marker_fallback: Style,
    /// Style for an active approval button.
    pub approval_button_active_style: Style,
    /// Style for an inactive approval button.
    pub approval_button_inactive_style: Style,
    /// Style for the selected completion.
    pub selected_completion_style: Style,
    /// Accent style for automatic permission mode.
    pub permission_auto_style: Style,
    /// User-card rail marker style.
    pub user_card_marker_style: Style,
    /// User-card accent style.
    pub user_card_accent_style: Style,
    /// Opens inline code spans.
    pub inline_code_open: Style,
    /// Opens completed task text.
    pub task_completed_open: Style,
    /// Tool stdout styling.
    pub tool_stdout_style: Style,
    /// Tool stderr styling.
    pub tool_stderr_style: Style,
    /// Link text color, worn alongside the underline.
    pub link_style: Style,
    /// Syntax-highlighting palette.
    pub syntax: SyntaxPalette,
}

impl Default for Theme {
    fn default() -> Self {
        Self::trogonai_dark()
    }
}

impl Theme {
    /// Historical dark palette, preserved byte-for-byte.
    #[must_use]
    pub fn trogonai_dark() -> Self {
        Self {
            name: "trogonai-dark".into(),
            light: false,
            divider_style: "\x1b[38;5;240m".into(),
            hint_style: "\x1b[38;5;255m".into(),
            statusline_style: "\x1b[38;5;245m".into(),
            tag_style: "\x1b[1;38;5;255m".into(),
            subtitle_style: "\x1b[1;38;5;255m".into(),
            system_notice_label_style: "\x1b[1;38;5;252m".into(),
            system_notice_text_style: "\x1b[38;5;250m".into(),
            dim_style: "\x1b[38;5;245m".into(),
            warning_style: "\x1b[38;5;252m".into(),
            green_style: "\x1b[38;5;252m".into(),
            red_style: "\x1b[38;5;252m".into(),
            diff_added_style: "\x1b[38;5;252m".into(),
            diff_removed_style: "\x1b[38;5;252m".into(),
            diff_added_marker_truecolor: "\x1b[38;2;48;164;108m".into(),
            diff_removed_marker_truecolor: "\x1b[38;2;229;72;77m".into(),
            diff_added_marker_fallback: "\x1b[38;5;71m".into(),
            diff_removed_marker_fallback: "\x1b[38;5;167m".into(),
            approval_button_active_style: "\x1b[48;5;255m\x1b[38;5;235m\x1b[1m".into(),
            approval_button_inactive_style: "\x1b[48;5;239m\x1b[38;5;255m".into(),
            selected_completion_style: "\x1b[1;38;5;255m".into(),
            permission_auto_style: "\x1b[38;5;252m".into(),
            user_card_marker_style: "\x1b[38;5;255m".into(),
            user_card_accent_style: "\x1b[38;5;252m".into(),
            inline_code_open: "\x1b[38;5;255m".into(),
            task_completed_open: "\x1b[38;5;252m".into(),
            tool_stdout_style: "\x1b[38;5;245m".into(),
            tool_stderr_style: "\x1b[38;5;252m".into(),
            link_style: "\x1b[38;5;75m".into(),
            syntax: SyntaxPalette {
                enabled: true,
                keyword_style: "\x1b[38;5;252m".into(),
                string_style: "\x1b[38;5;250m".into(),
                number_style: "\x1b[38;5;250m".into(),
                comment_style: "\x1b[38;5;245m".into(),
                function_style: "\x1b[38;5;252m".into(),
                variable_style: "\x1b[38;5;252m".into(),
                operator_style: "\x1b[38;5;252m".into(),
            },
        }
    }

    /// Historical light palette, preserved byte-for-byte.
    #[must_use]
    pub fn trogonai_light() -> Self {
        Self {
            name: "trogonai-light".into(),
            light: true,
            divider_style: "\x1b[38;5;250m".into(),
            hint_style: "\x1b[38;5;235m".into(),
            statusline_style: "\x1b[38;5;241m".into(),
            tag_style: "\x1b[1;38;5;235m".into(),
            subtitle_style: "\x1b[1;38;5;235m".into(),
            system_notice_label_style: "\x1b[1;38;5;238m".into(),
            system_notice_text_style: "\x1b[38;5;241m".into(),
            dim_style: "\x1b[38;5;247m".into(),
            warning_style: "\x1b[38;5;238m".into(),
            green_style: "\x1b[38;5;238m".into(),
            red_style: "\x1b[38;5;238m".into(),
            diff_added_style: "\x1b[38;5;238m".into(),
            diff_removed_style: "\x1b[38;5;238m".into(),
            diff_added_marker_truecolor: "\x1b[38;2;48;164;108m".into(),
            diff_removed_marker_truecolor: "\x1b[38;2;229;72;77m".into(),
            diff_added_marker_fallback: "\x1b[38;5;71m".into(),
            diff_removed_marker_fallback: "\x1b[38;5;167m".into(),
            approval_button_active_style: "\x1b[48;5;236m\x1b[38;5;255m\x1b[1m".into(),
            approval_button_inactive_style: "\x1b[48;5;251m\x1b[38;5;237m".into(),
            selected_completion_style: "\x1b[1;38;5;235m".into(),
            permission_auto_style: "\x1b[38;5;238m".into(),
            user_card_marker_style: "\x1b[38;5;235m".into(),
            user_card_accent_style: "\x1b[38;5;238m".into(),
            inline_code_open: "\x1b[38;5;235m".into(),
            task_completed_open: "\x1b[38;5;238m".into(),
            tool_stdout_style: "\x1b[38;5;245m".into(),
            tool_stderr_style: "\x1b[38;5;252m".into(),
            link_style: "\x1b[38;5;25m".into(),
            syntax: SyntaxPalette {
                enabled: true,
                keyword_style: "\x1b[38;5;238m".into(),
                string_style: "\x1b[38;5;241m".into(),
                number_style: "\x1b[38;5;241m".into(),
                comment_style: "\x1b[38;5;243m".into(),
                function_style: "\x1b[38;5;238m".into(),
                variable_style: "\x1b[38;5;238m".into(),
                operator_style: "\x1b[38;5;238m".into(),
            },
        }
    }

    /// Every slot escape in declaration order, syntax palette last.
    #[must_use]
    pub fn slot_escapes(&self) -> [&Style; 35] {
        [
            &self.divider_style,
            &self.hint_style,
            &self.statusline_style,
            &self.tag_style,
            &self.subtitle_style,
            &self.system_notice_label_style,
            &self.system_notice_text_style,
            &self.dim_style,
            &self.warning_style,
            &self.green_style,
            &self.red_style,
            &self.diff_added_style,
            &self.diff_removed_style,
            &self.diff_added_marker_truecolor,
            &self.diff_removed_marker_truecolor,
            &self.diff_added_marker_fallback,
            &self.diff_removed_marker_fallback,
            &self.approval_button_active_style,
            &self.approval_button_inactive_style,
            &self.selected_completion_style,
            &self.permission_auto_style,
            &self.user_card_marker_style,
            &self.user_card_accent_style,
            &self.inline_code_open,
            &self.task_completed_open,
            &self.tool_stdout_style,
            &self.tool_stderr_style,
            &self.link_style,
            &self.syntax.keyword_style,
            &self.syntax.string_style,
            &self.syntax.number_style,
            &self.syntax.comment_style,
            &self.syntax.function_style,
            &self.syntax.variable_style,
            &self.syntax.operator_style,
        ]
    }

    /// Closes inline code for this theme.
    #[must_use]
    pub fn inline_code_close(&self) -> &'static str {
        closing_for(&self.inline_code_open)
    }

    /// Closes completed-task text for this theme.
    #[must_use]
    pub fn task_completed_close(&self) -> &'static str {
        closing_for(&self.task_completed_open)
    }
}

/// Returns the builtin variant for a light/dark flag.
#[must_use]
pub fn builtin(light: bool) -> Theme {
    if light {
        Theme::trogonai_light()
    } else {
        Theme::trogonai_dark()
    }
}

thread_local! {
    static ACTIVE_THEME: RefCell<Theme> = RefCell::new(Theme::trogonai_dark());
}

/// Maximum length for a configured custom theme name stored at startup.
pub const MAX_THEME_SOURCE_NAME_BYTES: usize = 64;

/// Classifies a configured theme value (`TROGONAI_AGENT_THEME` or the settings `theme` key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeChoice {
    /// Pin the builtin light variant.
    PinLight,
    /// Pin the builtin dark variant.
    PinDark,
    /// Load a named theme file under `~/.trogonai-agent/themes`.
    Custom(String),
}

/// Classifies a configured theme value: light/dark pin the builtin variant,
/// anything else names a theme file under `~/.trogonai-agent/themes`.
#[must_use]
pub fn classify_value(value: &str) -> Option<ThemeChoice> {
    if value.is_empty() {
        return None;
    }
    if value.eq_ignore_ascii_case("light") {
        return Some(ThemeChoice::PinLight);
    }
    if value.eq_ignore_ascii_case("dark") {
        return Some(ThemeChoice::PinDark);
    }
    Some(ThemeChoice::Custom(value.to_owned()))
}

#[derive(Default)]
struct ThemeSourceState {
    name: Option<String>,
    variant_pinned: bool,
}

thread_local! {
    static THEME_SOURCE: RefCell<ThemeSourceState> = RefCell::new(ThemeSourceState::default());
}

/// Records where the active theme came from for live terminal re-resolution.
///
/// `name` is copied into bounded internal storage; callers may free their buffer
/// immediately after this returns.
pub fn set_source(name: Option<&str>, pinned: bool) {
    THEME_SOURCE.with(|source| {
        let mut source = source.borrow_mut();
        source.variant_pinned = pinned;
        source.name = name.and_then(|value| {
            if value.len() > MAX_THEME_SOURCE_NAME_BYTES {
                None
            } else {
                Some(value.to_owned())
            }
        });
    });
}

/// Returns the configured custom theme file key, when one was recorded.
#[must_use]
pub fn source_name() -> Option<String> {
    THEME_SOURCE.with(|source| source.borrow().name.clone())
}

/// Whether a configured light/dark pin locks live theme updates out.
#[must_use]
pub fn variant_pinned() -> bool {
    THEME_SOURCE.with(|source| source.borrow().variant_pinned)
}

/// Returns the theme currently applied to this thread.
#[must_use]
pub fn current() -> Theme {
    ACTIVE_THEME.with(|theme| theme.borrow().clone())
}

/// Applies a theme as the current thread-local active theme.
pub fn activate(theme: Theme) {
    ACTIVE_THEME.with(|active| *active.borrow_mut() = theme);
}

/// Parsed hex color with optional alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HexColor {
    /// RGB channels.
    pub rgb: Rgb,
    /// Alpha channel.
    pub alpha: u8,
}

/// Parses `#rgb`, `#rrggbb`, and `#rrggbbaa`.
#[must_use]
pub fn parse_hex_color(bytes: &str) -> Option<HexColor> {
    let hex = bytes.strip_prefix('#')?;
    match hex.len() {
        3 => {
            let r = u8::try_from(char::from(hex.as_bytes()[0]).to_digit(16)?).ok()?;
            let g = u8::try_from(char::from(hex.as_bytes()[1]).to_digit(16)?).ok()?;
            let b = u8::try_from(char::from(hex.as_bytes()[2]).to_digit(16)?).ok()?;
            Some(HexColor {
                rgb: Rgb::new(r * 17, g * 17, b * 17),
                alpha: 0xff,
            })
        }
        6 | 8 => {
            let count = hex.len() / 2;
            let mut channels = [0u8; 4];
            channels[3] = 0xff;
            let bytes = hex.as_bytes();
            for index in 0..count {
                let hi = u8::try_from(char::from(bytes[index * 2]).to_digit(16)?).ok()?;
                let lo = u8::try_from(char::from(bytes[index * 2 + 1]).to_digit(16)?).ok()?;
                channels[index] = hi * 16 + lo;
            }
            Some(HexColor {
                rgb: Rgb::new(channels[0], channels[1], channels[2]),
                alpha: channels[3],
            })
        }
        _ => None,
    }
}

/// Composites a possibly translucent color over a background.
#[must_use]
pub fn blend_over(fg: Rgb, alpha: u8, bg: Rgb) -> Rgb {
    if alpha == 0xff {
        return fg;
    }
    let a = u32::from(alpha);
    let inv = 0xff - a;
    Rgb::new(
        u8::try_from((u32::from(fg.r) * a + u32::from(bg.r) * inv + 127) / 255).unwrap_or(fg.r),
        u8::try_from((u32::from(fg.g) * a + u32::from(bg.g) * inv + 127) / 255).unwrap_or(fg.g),
        u8::try_from((u32::from(fg.b) * a + u32::from(bg.b) * inv + 127) / 255).unwrap_or(fg.b),
    )
}

const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

fn cube_level_index(value: u8) -> u8 {
    let mut best = 0u8;
    let mut best_dist = u32::MAX;
    for (index, level) in CUBE_LEVELS.iter().copied().enumerate() {
        let distance = u32::from(level.abs_diff(value));
        if distance < best_dist {
            best_dist = distance;
            best = u8::try_from(index).unwrap_or(0);
        }
    }
    best
}

fn color_distance(r1: u8, g1: u8, b1: u8, r2: u8, g2: u8, b2: u8) -> u32 {
    let dr = i32::from(r1) - i32::from(r2);
    let dg = i32::from(g1) - i32::from(g2);
    let db = i32::from(b1) - i32::from(b2);
    u32::try_from(dr * dr + dg * dg + db * db).unwrap_or(u32::MAX)
}

/// Maps RGB to the nearest xterm-256 palette index.
#[must_use]
pub fn rgb_to_ansi256(r: u8, g: u8, b: u8) -> u8 {
    let ri = cube_level_index(r);
    let gi = cube_level_index(g);
    let bi = cube_level_index(b);
    let cube_dist = color_distance(
        r,
        g,
        b,
        CUBE_LEVELS[usize::from(ri)],
        CUBE_LEVELS[usize::from(gi)],
        CUBE_LEVELS[usize::from(bi)],
    );

    let avg = (u32::from(r) + u32::from(g) + u32::from(b)) / 3;
    let gray_idx = if avg < 8 { 0 } else { ((avg - 8) / 10).min(23) };
    let gray_level = u8::try_from(8 + gray_idx * 10).unwrap_or(255);
    let gray_dist = color_distance(r, g, b, gray_level, gray_level, gray_level);

    if gray_dist < cube_dist {
        u8::try_from(232 + gray_idx).unwrap_or(255)
    } else {
        u8::try_from(16 + 36 * u32::from(ri) + 6 * u32::from(gi) + u32::from(bi)).unwrap_or(255)
    }
}

/// True when an SGR open sets the given parameter.
#[must_use]
pub fn sgr_has_param(open: &str, param: &str) -> bool {
    let mut rest = open;
    while let Some(start) = rest.find("\x1b[") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('m') else {
            return false;
        };
        let mut parts = after[..end].split(';');
        let mut skip = 0usize;
        while let Some(part) = parts.next() {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if part == "38" || part == "48" {
                if part == param {
                    return true;
                }
                let Some(mode) = parts.next() else {
                    break;
                };
                if mode == "2" {
                    skip = 3;
                } else if mode == "5" {
                    skip = 1;
                }
                continue;
            }
            if part == param {
                return true;
            }
        }
        rest = &after[end + 1..];
    }
    false
}

/// Closing sequence that fully neutralizes an SGR open.
#[must_use]
pub fn closing_for(open: &str) -> &'static str {
    let has_bg = sgr_has_param(open, "48");
    let has_bold = sgr_has_param(open, "1");
    let has_italic = sgr_has_param(open, "3");
    if has_bg {
        if has_bold && has_italic {
            return "\x1b[39m\x1b[49m\x1b[22m\x1b[23m";
        }
        if has_bold {
            return "\x1b[39m\x1b[49m\x1b[22m";
        }
        if has_italic {
            return "\x1b[39m\x1b[49m\x1b[23m";
        }
        return "\x1b[39m\x1b[49m";
    }
    if has_bold && has_italic {
        return "\x1b[39m\x1b[22m\x1b[23m";
    }
    if has_bold {
        return "\x1b[39m\x1b[22m";
    }
    if has_italic {
        return "\x1b[39m\x1b[23m";
    }
    "\x1b[39m"
}

/// Maximum theme file size accepted by the parser.
pub const MAX_THEME_BYTES: usize = 1024 * 1024;

/// Theme parse failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ParseError {
    /// The document is not a valid theme.
    #[error("invalid theme")]
    InvalidTheme,
}

/// Options controlling theme parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseOptions {
    /// Whether to emit truecolor escapes.
    pub truecolor: bool,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self { truecolor: true }
    }
}

/// Theme load failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum LoadError {
    /// The theme name is invalid.
    #[error("invalid theme name")]
    InvalidName,
    /// The theme file was not found.
    #[error("theme not found")]
    ThemeNotFound,
    /// The theme file is invalid.
    #[error("invalid theme")]
    InvalidTheme,
    /// Allocation failed.
    #[error("out of memory")]
    OutOfMemory,
}

#[derive(Debug, Clone, Copy, Default)]
struct SlotSpec {
    fg: Option<Rgb>,
    bg: Option<Rgb>,
    bold: bool,
    italic: bool,
}

fn slot_escape(spec: SlotSpec, truecolor: bool) -> String {
    let mut out = String::from("\x1b[");
    if spec.bold {
        out.push_str("1;");
    }
    if spec.italic {
        out.push_str("3;");
    }
    if let Some(fg) = spec.fg {
        write_color_param(&mut out, "38", fg, truecolor);
    }
    if let Some(bg) = spec.bg {
        if spec.fg.is_some() || spec.bold || spec.italic {
            out.push(';');
        }
        write_color_param(&mut out, "48", bg, truecolor);
    }
    out.push('m');
    out
}

fn write_color_param(out: &mut String, prefix: &str, rgb: Rgb, truecolor: bool) {
    if truecolor {
        let _ = write!(out, "{prefix};2;{};{};{}", rgb.r, rgb.g, rgb.b);
    } else {
        let _ = write!(out, "{prefix};5;{}", rgb_to_ansi256(rgb.r, rgb.g, rgb.b));
    }
}

fn json_string(value: &Value) -> Option<&str> {
    value.as_str()
}

fn parse_slot_spec(value: &Value) -> Result<SlotSpec, ParseError> {
    match value {
        Value::String(text) => {
            let parsed = parse_hex_color(text).ok_or(ParseError::InvalidTheme)?;
            if parsed.alpha != 0xff {
                return Err(ParseError::InvalidTheme);
            }
            Ok(SlotSpec {
                fg: Some(parsed.rgb),
                bg: None,
                bold: false,
                italic: false,
            })
        }
        Value::Object(object) => {
            let mut spec = SlotSpec::default();
            if let Some(fg) = object.get("fg") {
                let parsed = parse_hex_color(json_string(fg).ok_or(ParseError::InvalidTheme)?)
                    .ok_or(ParseError::InvalidTheme)?;
                if parsed.alpha != 0xff {
                    return Err(ParseError::InvalidTheme);
                }
                spec.fg = Some(parsed.rgb);
            }
            if let Some(bg) = object.get("bg") {
                let parsed = parse_hex_color(json_string(bg).ok_or(ParseError::InvalidTheme)?)
                    .ok_or(ParseError::InvalidTheme)?;
                if parsed.alpha != 0xff {
                    return Err(ParseError::InvalidTheme);
                }
                spec.bg = Some(parsed.rgb);
            }
            if let Some(bold) = object.get("bold") {
                spec.bold = bold.as_bool().ok_or(ParseError::InvalidTheme)?;
            }
            if let Some(italic) = object.get("italic") {
                spec.italic = italic.as_bool().ok_or(ParseError::InvalidTheme)?;
            }
            if spec.fg.is_none() && spec.bg.is_none() {
                return Err(ParseError::InvalidTheme);
            }
            Ok(spec)
        }
        _ => Err(ParseError::InvalidTheme),
    }
}

fn assign_slot_escape(theme: &mut Theme, json_key: &str, escape: String) {
    let assign = |field: &mut Style| *field = Style::from(escape.clone());
    match json_key {
        "divider" => assign(&mut theme.divider_style),
        "hint" => assign(&mut theme.hint_style),
        "statusline" => assign(&mut theme.statusline_style),
        "tag" => assign(&mut theme.tag_style),
        "subtitle" => assign(&mut theme.subtitle_style),
        "system_notice_label" => assign(&mut theme.system_notice_label_style),
        "system_notice_text" => assign(&mut theme.system_notice_text_style),
        "dim" => assign(&mut theme.dim_style),
        "warning" => assign(&mut theme.warning_style),
        "green" => assign(&mut theme.green_style),
        "red" => assign(&mut theme.red_style),
        "diff_added" => assign(&mut theme.diff_added_style),
        "diff_removed" => assign(&mut theme.diff_removed_style),
        "approval_button_active" => assign(&mut theme.approval_button_active_style),
        "approval_button_inactive" => assign(&mut theme.approval_button_inactive_style),
        "selected_completion" => assign(&mut theme.selected_completion_style),
        "permission_auto" => assign(&mut theme.permission_auto_style),
        "user_card_marker" => assign(&mut theme.user_card_marker_style),
        "user_card_accent" => assign(&mut theme.user_card_accent_style),
        "inline_code" => assign(&mut theme.inline_code_open),
        "task_completed" => assign(&mut theme.task_completed_open),
        "tool_stdout" => assign(&mut theme.tool_stdout_style),
        "tool_stderr" => assign(&mut theme.tool_stderr_style),
        "link" => assign(&mut theme.link_style),
        _ => {}
    }
}

fn apply_slot(theme: &mut Theme, json_key: &str, spec: SlotSpec, options: ParseOptions) -> Result<(), ParseError> {
    if json_key == "diff_added_marker" || json_key == "diff_removed_marker" {
        let fg = spec.fg.ok_or(ParseError::InvalidTheme)?;
        if spec.bg.is_some() || spec.bold || spec.italic {
            return Err(ParseError::InvalidTheme);
        }
        let truecolor = slot_escape(
            SlotSpec {
                fg: Some(fg),
                ..Default::default()
            },
            true,
        );
        let fallback = slot_escape(
            SlotSpec {
                fg: Some(fg),
                ..Default::default()
            },
            false,
        );
        if json_key.as_bytes().get(5) == Some(&b'a') {
            theme.diff_added_marker_truecolor = Style::from(truecolor);
            theme.diff_added_marker_fallback = Style::from(fallback);
        } else {
            theme.diff_removed_marker_truecolor = Style::from(truecolor);
            theme.diff_removed_marker_fallback = Style::from(fallback);
        }
        return Ok(());
    }
    assign_slot_escape(theme, json_key, slot_escape(spec, options.truecolor));
    Ok(())
}

fn apply_syntax(
    theme: &mut Theme,
    syntax: &serde_json::Map<String, Value>,
    options: ParseOptions,
) -> Result<(), ParseError> {
    for (key, value) in syntax {
        let spec = parse_slot_spec(value)?;
        let resolved = slot_escape(spec, options.truecolor);
        match key.as_str() {
            "keyword" => theme.syntax.keyword_style = Style::from(resolved),
            "string" => theme.syntax.string_style = Style::from(resolved),
            "number" => theme.syntax.number_style = Style::from(resolved),
            "comment" => theme.syntax.comment_style = Style::from(resolved),
            "function" => theme.syntax.function_style = Style::from(resolved),
            "variable" => theme.syntax.variable_style = Style::from(resolved),
            "operator" => theme.syntax.operator_style = Style::from(resolved),
            _ => {}
        }
    }
    Ok(())
}

fn looks_like_vscode(root: &serde_json::Map<String, Value>) -> bool {
    if root.get("tokenColors").and_then(Value::as_array).is_some() {
        return true;
    }
    if let Some(colors) = root.get("colors").and_then(Value::as_object) {
        return colors.keys().any(|key| key.contains('.'));
    }
    false
}

fn parse_native(root: &serde_json::Map<String, Value>, options: ParseOptions) -> Result<Theme, ParseError> {
    let mut light = false;
    if let Some(type_value) = root.get("type").and_then(json_string) {
        if type_value.eq_ignore_ascii_case("light") {
            light = true;
        } else if !type_value.eq_ignore_ascii_case("dark") {
            return Err(ParseError::InvalidTheme);
        }
    }
    let mut theme = builtin(light);
    if let Some(name) = root.get("name").and_then(json_string) {
        if name.is_empty() {
            return Err(ParseError::InvalidTheme);
        }
        theme.name = name.to_owned();
    }
    if let Some(colors) = root.get("colors").and_then(Value::as_object) {
        for (key, value) in colors {
            let spec = parse_slot_spec(value)?;
            apply_slot(&mut theme, key, spec, options)?;
        }
    }
    if let Some(syntax) = root.get("syntax") {
        match syntax {
            Value::Object(syntax) => apply_syntax(&mut theme, syntax, options)?,
            Value::Bool(enabled) => theme.syntax.enabled = *enabled,
            _ => return Err(ParseError::InvalidTheme),
        }
    }
    Ok(theme)
}

struct VsCodeSlot {
    key: &'static str,
    sources: &'static [&'static str],
    bg_sources: &'static [&'static str],
    bold: bool,
}

const VSCODE_SLOT_MAP: [VsCodeSlot; 26] = [
    VsCodeSlot {
        key: "divider",
        sources: &["editorLineNumber.foreground", "panel.border"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "hint",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "statusline",
        sources: &["statusBar.foreground", "editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "tag",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: true,
    },
    VsCodeSlot {
        key: "subtitle",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: true,
    },
    VsCodeSlot {
        key: "system_notice_label",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: true,
    },
    VsCodeSlot {
        key: "system_notice_text",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "dim",
        sources: &["editorLineNumber.foreground", "editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "link",
        sources: &["textLink.foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "warning",
        sources: &["editorWarning.foreground", "terminal.ansiYellow"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "green",
        sources: &["terminal.ansiGreen"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "red",
        sources: &["terminal.ansiRed"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "diff_added",
        sources: &["editorGutter.addedBackground", "terminal.ansiGreen"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "diff_removed",
        sources: &["editorGutter.deletedBackground", "terminal.ansiRed"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "diff_added_marker",
        sources: &["editorGutter.addedBackground", "terminal.ansiGreen"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "diff_removed_marker",
        sources: &["editorGutter.deletedBackground", "terminal.ansiRed"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "approval_button_active",
        sources: &["button.foreground", "editor.background"],
        bg_sources: &["button.background", "editor.foreground"],
        bold: true,
    },
    VsCodeSlot {
        key: "approval_button_inactive",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &["editor.lineHighlightBackground"],
        bold: false,
    },
    VsCodeSlot {
        key: "selected_completion",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: true,
    },
    VsCodeSlot {
        key: "permission_auto",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "user_card_marker",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "user_card_accent",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "inline_code",
        sources: &["terminal.ansiCyan", "editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "task_completed",
        sources: &["terminal.ansiGreen", "editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "tool_stdout",
        sources: &["terminal.foreground", "editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "tool_stderr",
        sources: &["editorWarning.foreground", "terminal.foreground", "editor.foreground"],
        bg_sources: &[],
        bold: false,
    },
];

struct ScopeMatch {
    rgb: Rgb,
    bold: bool,
    italic: bool,
}

fn vscode_color(colors: Option<&serde_json::Map<String, Value>>, sources: &[&str], bg: Rgb) -> Option<Rgb> {
    let map = colors?;
    sources.iter().find_map(|key| {
        let value = map.get(*key)?;
        let text = json_string(value)?;
        let parsed = parse_hex_color(text)?;
        Some(blend_over(parsed.rgb, parsed.alpha, bg))
    })
}

fn scope_alternatives_score(scopes: &str, want: &str) -> u8 {
    let mut best = 0u8;
    for part in scopes.split(',') {
        let alt = part.trim_matches(|c: char| c == ' ' || c == '\t');
        if alt.contains(' ') {
            continue;
        }
        if alt == want {
            best = best.max(2);
        } else if alt.starts_with(want) && alt.len() > want.len() && alt.as_bytes().get(want.len()) == Some(&b'.') {
            best = best.max(1);
        }
    }
    best
}

fn token_color_match(token_colors: &[Value], want: &str, bg: Rgb) -> Option<ScopeMatch> {
    let mut best_score = 0u8;
    let mut best: Option<ScopeMatch> = None;
    for entry in token_colors {
        let object = entry.as_object()?;
        let settings = object.get("settings")?.as_object()?;
        let foreground = settings
            .get("foreground")
            .and_then(json_string)
            .and_then(parse_hex_color)
            .map(|parsed| blend_over(parsed.rgb, parsed.alpha, bg))?;
        let score = match object.get("scope") {
            Some(Value::String(scope)) => scope_alternatives_score(scope, want),
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(json_string)
                .map(|scope| scope_alternatives_score(scope, want))
                .max()
                .unwrap_or(0),
            _ => 0,
        };
        if score == 0 || score < best_score {
            continue;
        }
        let mut bold = false;
        let mut italic = false;
        if let Some(font_style) = settings.get("fontStyle").and_then(json_string) {
            bold = font_style.contains("bold");
            italic = font_style.contains("italic");
        }
        best_score = score;
        best = Some(ScopeMatch {
            rgb: foreground,
            bold,
            italic,
        });
    }
    best
}

fn parse_vscode(root: &serde_json::Map<String, Value>, options: ParseOptions) -> Result<Theme, ParseError> {
    let colors = root.get("colors").and_then(Value::as_object);
    let declared_bg = vscode_color(colors, &["editor.background"], Rgb::new(0, 0, 0));
    let mut light = false;
    if let Some(type_string) = root.get("type").and_then(json_string) {
        if type_string.eq_ignore_ascii_case("light") || type_string.eq_ignore_ascii_case("hc-light") {
            light = true;
        } else if type_string.eq_ignore_ascii_case("dark") || type_string.eq_ignore_ascii_case("hc") {
            light = false;
        } else {
            return Err(ParseError::InvalidTheme);
        }
    } else if let Some(bg) = declared_bg {
        let luminance = (u32::from(bg.r) * 299 + u32::from(bg.g) * 587 + u32::from(bg.b) * 114) / 1000;
        light = luminance >= 128;
    }
    let blend_bg = declared_bg.unwrap_or(if light {
        Rgb::new(0xff, 0xff, 0xff)
    } else {
        Rgb::new(0, 0, 0)
    });
    let mut theme = builtin(light);
    if let Some(name) = root.get("name").and_then(json_string)
        && !name.is_empty()
    {
        theme.name = name.to_owned();
    }
    for mapping in VSCODE_SLOT_MAP {
        let fg = vscode_color(colors, mapping.sources, blend_bg);
        let bg = vscode_color(colors, mapping.bg_sources, blend_bg);
        if fg.is_none() && bg.is_none() {
            continue;
        }
        apply_slot(
            &mut theme,
            mapping.key,
            SlotSpec {
                fg,
                bg,
                bold: mapping.bold,
                italic: false,
            },
            options,
        )?;
    }
    if let Some(token_colors) = root.get("tokenColors").and_then(Value::as_array) {
        for (slot, scope) in [
            ("keyword", "keyword"),
            ("string", "string"),
            ("number", "constant.numeric"),
            ("comment", "comment"),
            ("function", "entity.name.function"),
            ("variable", "variable"),
            ("operator", "keyword.operator"),
        ] {
            if let Some(scope_match) = token_color_match(token_colors, scope, blend_bg) {
                let resolved = slot_escape(
                    SlotSpec {
                        fg: Some(scope_match.rgb),
                        bg: None,
                        bold: scope_match.bold,
                        italic: scope_match.italic,
                    },
                    options.truecolor,
                );
                match slot {
                    "keyword" => theme.syntax.keyword_style = Style::from(resolved),
                    "string" => theme.syntax.string_style = Style::from(resolved),
                    "number" => theme.syntax.number_style = Style::from(resolved),
                    "comment" => theme.syntax.comment_style = Style::from(resolved),
                    "function" => theme.syntax.function_style = Style::from(resolved),
                    "variable" => theme.syntax.variable_style = Style::from(resolved),
                    "operator" => theme.syntax.operator_style = Style::from(resolved),
                    _ => {}
                }
            }
        }
    }
    Ok(theme)
}

/// Parses a theme.json document.
pub fn parse(bytes: &str, options: ParseOptions) -> Result<Theme, ParseError> {
    let parsed: Value = serde_json::from_str(bytes).map_err(|_| ParseError::InvalidTheme)?;
    let root = parsed.as_object().ok_or(ParseError::InvalidTheme)?;
    if looks_like_vscode(root) {
        parse_vscode(root, options)
    } else {
        parse_native(root, options)
    }
}

/// Returns the sibling variant name for `-dark`/`-light` file naming.
pub fn sibling_name(name: &str, want_light: bool) -> Option<String> {
    for suffix in ["-dark", "-light", "_dark", "_light"] {
        if name.len() <= suffix.len() {
            continue;
        }
        let tail = &name[name.len() - suffix.len()..];
        if !tail.eq_ignore_ascii_case(suffix) {
            continue;
        }
        let is_light_suffix = suffix.contains("light");
        if is_light_suffix == want_light {
            return None;
        }
        let base = &name[..name.len() - suffix.len()];
        let replacement = if tail.as_bytes().get(1).is_some_and(u8::is_ascii_uppercase) {
            if want_light { "Light" } else { "Dark" }
        } else if want_light {
            "light"
        } else {
            "dark"
        };
        return Some(format!("{base}{}{replacement}", &suffix[..1]));
    }
    None
}

/// Validates a theme name before touching disk.
pub fn validate_theme_name(name: &str) -> Result<(), LoadError> {
    if name.is_empty() || name.len() > 64 {
        return Err(LoadError::InvalidName);
    }
    if name == "." || name == ".." {
        return Err(LoadError::InvalidName);
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' || byte == b'.')
    {
        return Err(LoadError::InvalidName);
    }
    Ok(())
}

/// Reads one named theme file through the host-provided directory reader.
pub trait NamedThemeReader {
    /// Reads `~/.trogonai-agent/themes/<name>.json` as UTF-8 text.
    ///
    /// # Errors
    ///
    /// [`LoadError`] when the name is invalid, the file is missing, or the
    /// bytes are not a valid theme document.
    fn read_theme_file(&self, name: &str) -> Result<String, LoadError>;
}

/// Loads one named theme from disk.
pub fn load_named(reader: &dyn NamedThemeReader, name: &str, options: ParseOptions) -> Result<Theme, LoadError> {
    validate_theme_name(name)?;
    parse_named_bytes(&reader.read_theme_file(name)?, options)
}

/// Resolves a named theme for the terminal's detected mode.
///
/// Any load failure falls back to the caller's builtin variant by returning `None`.
pub fn resolve_named(
    reader: &dyn NamedThemeReader,
    name: &str,
    terminal_light: bool,
    options: ParseOptions,
) -> Option<Theme> {
    let theme = match load_named(reader, name, options) {
        Ok(theme) => theme,
        Err(_) => return None,
    };
    if theme.light == terminal_light {
        return Some(theme);
    }
    let sibling = sibling_name(name, terminal_light)?;
    let swapped = load_named(reader, &sibling, options).ok()?;
    if swapped.light == terminal_light {
        Some(swapped)
    } else {
        None
    }
}

/// Parses theme bytes after a caller reads them from disk.
pub fn parse_named_bytes(bytes: &str, options: ParseOptions) -> Result<Theme, LoadError> {
    if bytes.len() > MAX_THEME_BYTES {
        return Err(LoadError::InvalidTheme);
    }
    parse(bytes, options).map_err(|_| LoadError::InvalidTheme)
}

#[cfg(test)]
mod tests {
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
}
