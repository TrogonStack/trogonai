//! The pages the runtime prints when it is asked what it can do.

use std::num::NonZeroUsize;

use trogonai_harness_text::{visible_width, visible_width_ignoring_ansi};

use crate::spec::{
    HelpEntrySummary, SlashRegistry, TopLevelExample, TopLevelFlag, TopLevelHelpEntry, TopLevelKind, TopLevelRegistry,
    TopLevelResource,
};

mod constants;
pub use constants::TOP_LEVEL_HELP_DEFAULT_WIDTH;

/// Whether a help page carries terminal escapes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HelpStyle {
    /// Text only, for a pipe or a file.
    #[default]
    Plain,
    /// Bold headings, dim prose, underlined links.
    Ansi,
}

/// What one run of text is, which is what decides how it is styled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelpRole {
    /// The product name in the banner.
    Brand,
    /// A section heading.
    Heading,
    /// Something meant to be typed back.
    Syntax,
    /// Prose around the commands.
    Muted,
    /// The name of a pointer off the page.
    Label,
    /// A URL.
    Link,
}

/// The overview page, unstyled.
#[must_use]
pub fn render_top_level_help(registry: TopLevelRegistry, columns: Option<NonZeroUsize>, version: &str) -> String {
    render_top_level_help_with_style(registry, columns, version, HelpStyle::Plain)
}

/// The overview page.
///
/// A terminal with no columns is not a terminal, so the absence is the absence.
#[must_use]
pub fn render_top_level_help_with_style(
    registry: TopLevelRegistry,
    columns: Option<NonZeroUsize>,
    version: &str,
    style: HelpStyle,
) -> String {
    let width = columns.map_or(TOP_LEVEL_HELP_DEFAULT_WIDTH, NonZeroUsize::get);
    let command_usage_width = max_top_level_help_usage_width(registry);
    let flag_usage_width = max_top_level_flag_usage_width(registry);
    let resource_label_width = max_top_level_resource_label_width(registry);

    let mut out = String::new();

    write_styled(&mut out, style, HelpRole::Brand, "TrogonAI Agent");
    out.push(' ');
    out.push_str(style_start(style, HelpRole::Muted));
    out.push('v');
    out.push_str(version);
    out.push_str(style_end(style));
    out.push('\n');
    write_wrapped_styled_line(&mut out, "", "", registry.description, width, style, HelpRole::Muted);
    out.push('\n');
    write_wrapped_styled_line(
        &mut out,
        "",
        "",
        registry.interactive_hint,
        width,
        style,
        HelpRole::Muted,
    );

    write_section_heading(&mut out, style, "Usage:");
    write_wrapped_styled_line(
        &mut out,
        "  ",
        "  ",
        "trogonai-agent [flags]",
        width,
        style,
        HelpRole::Syntax,
    );
    write_wrapped_styled_line(
        &mut out,
        "  ",
        "  ",
        "trogonai-agent <command> [...flags] [...args]",
        width,
        style,
        HelpRole::Syntax,
    );

    write_section_heading(&mut out, style, "Commands:");
    for (group_index, group) in registry.help_groups.iter().enumerate() {
        if group_index > 0 {
            out.push('\n');
        }
        for entry in group.entries {
            write_top_level_help_entry(&mut out, registry, *entry, command_usage_width, width, style);
        }
    }

    write_section_heading(&mut out, style, "Flags:");
    for flag in registry.flags {
        write_top_level_flag(&mut out, *flag, flag_usage_width, width, style);
    }
    out.push('\n');

    write_styled(&mut out, style, HelpRole::Heading, "Examples:");
    out.push('\n');
    for example in registry.examples {
        write_top_level_example(&mut out, *example, width, style);
    }

    for note in registry.notes {
        write_wrapped_styled_line(&mut out, "", "", note, width, style, HelpRole::Muted);
    }

    if !registry.resources.is_empty() {
        out.push('\n');
    }
    for resource in registry.resources {
        write_top_level_resource(&mut out, *resource, resource_label_width, width, style);
    }

    out
}

/// One command's own page, or `None` when the registry has no such command.
#[must_use]
pub fn render_top_level_command_help(registry: TopLevelRegistry, kind: TopLevelKind) -> Option<String> {
    let spec = registry.spec(kind)?;
    let mut out = String::new();

    out.push_str("trogonai-agent ");
    out.push_str(spec.token);
    out.push_str("\n\n");
    out.push_str(spec.summary);
    out.push_str("\n\nUsage:\n");
    out.push_str("  trogonai-agent ");
    out.push_str(spec.usage);
    out.push('\n');

    if !spec.options.is_empty() {
        let flag_width = spec.options.iter().map(|option| option.flag.len()).max().unwrap_or(0);

        out.push_str("\nOptions:\n");
        for option in spec.options {
            out.push_str("  ");
            out.push_str(option.flag);
            write_padding(&mut out, flag_width - option.flag.len() + 2);
            out.push_str(option.description);
            out.push('\n');
        }
    }

    if !spec.details.is_empty() {
        out.push('\n');
        for line in spec.details {
            out.push_str(line);
            out.push('\n');
        }
    }

    Some(out)
}

/// Every listed slash command, as one line for `/help`.
#[must_use]
pub fn render_slash_help(registry: SlashRegistry<'_>) -> String {
    let mut out = String::new();
    let mut first = true;
    for spec in registry.commands() {
        let Some(catalog) = spec.catalog else {
            continue;
        };
        if !first {
            out.push(' ');
        }
        first = false;
        out.push_str(catalog.help_entry);
    }
    out
}

/// The handful of slash commands worth naming before anything has been typed.
#[must_use]
pub fn render_slash_welcome(registry: SlashRegistry<'_>) -> String {
    let mut out = String::new();
    let mut first = true;
    for spec in registry.commands() {
        if !spec.show_in_welcome {
            continue;
        }
        if !first {
            out.push_str("  ");
        }
        first = false;
        out.push_str(spec.command);
    }
    out
}

/// How wide the left column of the command overview has to be.
fn max_top_level_help_usage_width(registry: TopLevelRegistry) -> usize {
    registry
        .help_groups
        .iter()
        .flat_map(|group| group.entries.iter())
        .filter(|entry| !hidden(registry, **entry))
        .map(|entry| entry.usage.len())
        .max()
        .unwrap_or(0)
}

/// How wide the left column of the flag list has to be.
fn max_top_level_flag_usage_width(registry: TopLevelRegistry) -> usize {
    registry.flags.iter().map(|flag| flag.usage.len()).max().unwrap_or(0)
}

/// How wide the left column of the pointers has to be.
fn max_top_level_resource_label_width(registry: TopLevelRegistry) -> usize {
    registry
        .resources
        .iter()
        .map(|resource| visible_width(resource.label))
        .max()
        .unwrap_or(0)
}

/// Whether the command an overview line stands for keeps itself off the page.
fn hidden(registry: TopLevelRegistry, entry: TopLevelHelpEntry) -> bool {
    entry
        .kind()
        .is_some_and(|kind| registry.spec(kind).is_some_and(|spec| spec.hidden_from_top_level_help))
}

/// One line of the command overview.
fn write_top_level_help_entry(
    out: &mut String,
    registry: TopLevelRegistry,
    entry: TopLevelHelpEntry,
    usage_width: usize,
    columns: usize,
    style: HelpStyle,
) {
    if hidden(registry, entry) {
        return;
    }
    let summary = match entry.summary {
        HelpEntrySummary::Line(summary) => summary,
        HelpEntrySummary::Command(kind) => match registry.spec(kind) {
            Some(spec) => spec.summary,
            None => return,
        },
    };
    let mut prefix = String::from("  ");
    prefix.push_str(style_start(style, HelpRole::Syntax));
    prefix.push_str(entry.usage);
    prefix.push_str(style_end(style));
    write_padding(&mut prefix, usage_width.saturating_sub(entry.usage.len()) + 2);
    let mut continuation = String::from("  ");
    write_padding(&mut continuation, usage_width + 2);
    write_wrapped_line(out, &prefix, &continuation, summary, columns);
}

/// One line of the flag list.
fn write_top_level_flag(out: &mut String, flag: TopLevelFlag, usage_width: usize, columns: usize, style: HelpStyle) {
    let mut prefix = String::from("  ");
    prefix.push_str(style_start(style, HelpRole::Syntax));
    prefix.push_str(flag.usage);
    prefix.push_str(style_end(style));
    write_padding(&mut prefix, usage_width.saturating_sub(flag.usage.len()) + 2);
    let mut continuation = String::from("  ");
    write_padding(&mut continuation, usage_width + 2);
    write_wrapped_line(out, &prefix, &continuation, flag.description, columns);
}

/// One example call and what it is for.
fn write_top_level_example(out: &mut String, example: TopLevelExample, columns: usize, style: HelpStyle) {
    write_wrapped_styled_line(out, "  ", "  ", example.command, columns, style, HelpRole::Syntax);
    write_wrapped_styled_line(
        out,
        "      ",
        "      ",
        example.description,
        columns,
        style,
        HelpRole::Muted,
    );
    out.push('\n');
}

/// One pointer off the page.
fn write_top_level_resource(
    out: &mut String,
    resource: TopLevelResource,
    label_width: usize,
    columns: usize,
    style: HelpStyle,
) {
    let mut prefix = String::from(style_start(style, HelpRole::Label));
    prefix.push_str(resource.label);
    prefix.push_str(style_end(style));
    write_padding(
        &mut prefix,
        label_width.saturating_sub(visible_width(resource.label)) + 2,
    );
    let value_role = if resource.link {
        HelpRole::Link
    } else {
        HelpRole::Syntax
    };
    write_wrapped_styled_line(out, &prefix, "  ", resource.value, columns, style, value_role);
}

/// A blank line, a heading, and a newline.
fn write_section_heading(out: &mut String, style: HelpStyle, heading: &str) {
    out.push('\n');
    write_styled(out, style, HelpRole::Heading, heading);
    out.push('\n');
}

/// Text with its role's escapes around it.
fn write_styled(out: &mut String, style: HelpStyle, role: HelpRole, text: &str) {
    out.push_str(style_start(style, role));
    out.push_str(text);
    out.push_str(style_end(style));
}

/// The escape that begins a run of text in one role.
fn style_start(style: HelpStyle, role: HelpRole) -> &'static str {
    if style == HelpStyle::Plain {
        return "";
    }
    match role {
        HelpRole::Brand | HelpRole::Heading | HelpRole::Label => "\x1b[1m",
        HelpRole::Syntax => "\x1b[39m",
        HelpRole::Muted => "\x1b[38;5;243m",
        HelpRole::Link => "\x1b[4m",
    }
}

/// The escape that ends any run of styled text.
fn style_end(style: HelpStyle) -> &'static str {
    match style {
        HelpStyle::Ansi => "\x1b[0m",
        HelpStyle::Plain => "",
    }
}

/// A wrapped line whose text carries one role's escapes.
fn write_wrapped_styled_line(
    out: &mut String,
    prefix: &str,
    continuation_prefix: &str,
    text: &str,
    columns: usize,
    style: HelpStyle,
    role: HelpRole,
) {
    write_wrapped_line_decorated(
        out,
        prefix,
        continuation_prefix,
        text,
        columns,
        style_start(style, role),
        style_end(style),
    );
}

/// A wrapped line of plain text.
fn write_wrapped_line(out: &mut String, prefix: &str, continuation_prefix: &str, text: &str, columns: usize) {
    write_wrapped_line_decorated(out, prefix, continuation_prefix, text, columns, "", "");
}

/// Text wrapped to the columns left over after its prefix.
///
/// The escapes are reopened on every wrapped line rather than left running
/// across the newline, because a line that ends mid-escape is a line no pager
/// can be cut at.
fn write_wrapped_line_decorated(
    out: &mut String,
    prefix: &str,
    continuation_prefix: &str,
    text: &str,
    columns: usize,
    text_start: &str,
    text_end: &str,
) {
    let prefix_width = visible_width_ignoring_ansi(prefix);
    let continuation_width = visible_width_ignoring_ansi(continuation_prefix);
    let mut budget = columns.checked_sub(prefix_width).filter(|left| *left > 0);
    let mut line_width = 0;

    out.push_str(prefix);
    out.push_str(text_start);
    for word in text.split(' ').filter(|word| !word.is_empty()) {
        let word_width = visible_width_ignoring_ansi(word);
        if line_width == 0 {
            out.push_str(word);
            line_width = word_width;
            continue;
        }
        if line_width + 1 + word_width <= budget.unwrap_or(1) {
            out.push(' ');
            out.push_str(word);
            line_width += 1 + word_width;
            continue;
        }
        out.push_str(text_end);
        out.push('\n');
        out.push_str(continuation_prefix);
        out.push_str(text_start);
        budget = columns.checked_sub(continuation_width).filter(|left| *left > 0);
        out.push_str(word);
        line_width = word_width;
    }
    out.push_str(text_end);
    out.push('\n');
}

/// A run of spaces.
fn write_padding(out: &mut String, count: usize) {
    for _ in 0..count {
        out.push(' ');
    }
}

#[cfg(test)]
mod tests;
