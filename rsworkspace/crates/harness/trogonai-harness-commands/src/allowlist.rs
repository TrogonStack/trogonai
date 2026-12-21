//! Reading and showing the rules `/permissions` keeps.

use std::fmt::Write as _;

use trogonai_harness_config::{AllowlistResetScope, PermissionScope, PermissionSourceViews};
use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_permissions::{DomainPattern, PermissionName, PermissionRule, WEB_FETCH_PERMISSION};
use trogonai_harness_types::ToolName;

mod constants;
pub use constants::PERMISSIONS_USAGE;
use constants::{ALLOWLIST_CATEGORIES, WORKSPACE_PATH_PERMISSIONS, WRITE_CANNOT_FAIL};

/// Which of the four things a `/permissions remember` line is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowlistKind {
    /// A shell command.
    Command,
    /// A tool, or a category of them.
    Tool,
    /// A URL somebody may open.
    Url,
    /// A domain a fetch may reach.
    WebFetchDomain,
}

/// What a `/permissions remember` line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowlistTarget {
    /// Which of the four things it is about.
    pub kind: AllowlistKind,
    /// The permission category the rule is filed under.
    pub category: String,
    /// The targets within that category it covers.
    pub pattern: String,
}

/// Whether `text` opens with `word` as a whole word.
#[must_use]
pub fn starts_with_word(text: &str, word: &str) -> bool {
    let text = text.as_bytes();
    let word = word.as_bytes();
    if text.len() < word.len() || !text[..word.len()].eq_ignore_ascii_case(word) {
        return false;
    }
    text.len() == word.len() || text[word.len()] == b' ' || text[word.len()] == b'\t'
}

/// The first word of `text` and whatever follows it, or `None` if it holds none.
#[must_use]
pub fn split_first_word(text: &str) -> Option<(&str, &str)> {
    let trimmed = trim_blanks(text);
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find([' ', '\t']) {
        Some(index) => Some((&trimmed[..index], trimmed[index + 1..].trim_start_matches([' ', '\t']))),
        None => Some((trimmed, "")),
    }
}

/// What was quoted, or everything that is left when nothing was.
///
/// An opening quote with nothing closing it takes the rest of the line, because
/// a person who typed one meant the whole thing to be one argument.
#[must_use]
pub fn quoted_or_rest(raw: &str) -> &str {
    let trimmed = trim_blanks(raw);
    let Some(rest) = trimmed.strip_prefix('"') else {
        return trimmed;
    };
    match rest.find('"') {
        Some(close) => &rest[..close],
        None => rest,
    }
}

/// What `raw` asks to be remembered, or `None` if it asks for nothing the runtime keeps.
#[must_use]
pub fn parse_allowlist_target(raw: &str, is_registered_tool: impl Fn(&str) -> bool) -> Option<AllowlistTarget> {
    let (word, rest) = split_first_word(raw)?;
    let pattern = quoted_or_rest(rest);
    if pattern.is_empty() {
        return None;
    }

    if word.eq_ignore_ascii_case("web-fetch-domain") {
        let canonical = DomainPattern::parse(pattern).ok()?;
        return Some(AllowlistTarget {
            kind: AllowlistKind::WebFetchDomain,
            category: WEB_FETCH_PERMISSION.to_owned(),
            pattern: canonical.as_str().to_owned(),
        });
    }
    if word.eq_ignore_ascii_case("command") {
        return Some(AllowlistTarget {
            kind: AllowlistKind::Command,
            category: "bash".to_owned(),
            pattern: pattern.to_owned(),
        });
    }
    if word.eq_ignore_ascii_case("url") {
        return Some(AllowlistTarget {
            kind: AllowlistKind::Url,
            category: "url".to_owned(),
            pattern: pattern.to_owned(),
        });
    }
    if word.eq_ignore_ascii_case("tool") {
        if pattern == WEB_FETCH_PERMISSION || !is_known_allowlist_tool(pattern, is_registered_tool) {
            return None;
        }
        return Some(AllowlistTarget {
            kind: AllowlistKind::Tool,
            category: PermissionName::for_tool(&ToolName::new(pattern).ok()?)
                .as_str()
                .to_owned(),
            pattern: "*".to_owned(),
        });
    }
    None
}

/// Whether `name` names a tool or a category a rule may be written about.
#[must_use]
pub fn is_known_allowlist_tool(name: &str, is_registered_tool: impl Fn(&str) -> bool) -> bool {
    is_registered_tool(name) || ALLOWLIST_CATEGORIES.contains(&name)
}

/// Which rules `/permissions reset` was asked to forget, or `None` for a scope
/// The runtime does not keep.
#[must_use]
pub fn parse_allowlist_reset_scope(raw: &str) -> Option<AllowlistResetScope> {
    let trimmed = trim_blanks(raw);
    for (scope, words) in [
        (AllowlistResetScope::All, ["all", "all"]),
        (AllowlistResetScope::Commands, ["command", "commands"]),
        (AllowlistResetScope::Tools, ["tool", "tools"]),
        (AllowlistResetScope::Urls, ["url", "urls"]),
        (
            AllowlistResetScope::WebFetchDomains,
            ["web-fetch-domain", "web-fetch-domains"],
        ),
    ] {
        if words.iter().any(|word| trimmed.eq_ignore_ascii_case(word)) {
            return Some(scope);
        }
    }
    None
}

/// How the scope is written back to the person who typed it.
#[must_use]
pub const fn allowlist_reset_scope_label(scope: AllowlistResetScope) -> &'static str {
    match scope {
        AllowlistResetScope::All => "all",
        AllowlistResetScope::Commands => "commands",
        AllowlistResetScope::Tools => "tools",
        AllowlistResetScope::Urls => "urls",
        AllowlistResetScope::WebFetchDomains => "web-fetch-domains",
    }
}

/// Whose rules `/permissions` was asked to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AllowlistView {
    /// The ones in force, whichever file states them.
    #[default]
    Effective,
    /// The ones this workspace states.
    Local,
    /// The ones the person's own settings state.
    User,
}

impl AllowlistView {
    /// What this view is called when it heads a list of rules.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Effective => "effective",
            Self::Local => "local",
            Self::User => "user",
        }
    }
}

/// Which rules were asked for, or `None` for a view the runtime does not offer.
///
/// Asking for nothing asks for the ones in force.
#[must_use]
pub fn parse_allowlist_view(raw: &str) -> Option<AllowlistView> {
    let trimmed = trim_blanks(raw);
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("effective") {
        return Some(AllowlistView::Effective);
    }
    if trimmed.eq_ignore_ascii_case("local") {
        return Some(AllowlistView::Local);
    }
    if trimmed.eq_ignore_ascii_case("user") {
        return Some(AllowlistView::User);
    }
    None
}

/// What is standing in front of the rules being shown, when something is.
#[must_use]
pub fn permission_shadow_label(views: &PermissionSourceViews, scope: &PermissionScope) -> Option<&'static str> {
    if !matches!(scope, PermissionScope::User) {
        return None;
    }
    let user = views.user.as_ref()?;
    if user.rules().is_empty() || !views.user_shadowed_by_local() {
        return None;
    }
    Some("local settings")
}

/// Which heading a rule is printed under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowlistDisplayKind {
    Tool,
    Command,
    Url,
    WebFetchDomain,
}

impl AllowlistDisplayKind {
    const fn heading(self) -> &'static str {
        match self {
            Self::Tool => "  tools:\n",
            Self::Command => "  commands:\n",
            Self::Url => "  urls:\n",
            Self::WebFetchDomain => "  web-fetch domains:\n",
        }
    }
}

/// One line of the printed block: a heading kind and the name in front of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AllowlistRuleGroup<'rule> {
    kind: AllowlistDisplayKind,
    name: &'rule str,
}

/// Whether any of `rules` would be printed.
///
/// A set that holds only denials and half-written fetch domains prints nothing,
/// which is not the same as holding no rules at all.
#[must_use]
pub fn has_allowlist_rules(rules: &[PermissionRule]) -> bool {
    rules.iter().any(displayable)
}

/// Writes the rules, grouped under one heading per kind.
pub fn write_allowlist_rule_groups(out: &mut String, rules: &[PermissionRule]) {
    for kind in [
        AllowlistDisplayKind::Tool,
        AllowlistDisplayKind::Command,
        AllowlistDisplayKind::Url,
        AllowlistDisplayKind::WebFetchDomain,
    ] {
        write_allowlist_section(out, rules, kind);
    }
}

fn write_allowlist_section(out: &mut String, rules: &[PermissionRule], kind: AllowlistDisplayKind) {
    if !rules
        .iter()
        .filter(|rule| displayable(rule))
        .any(|rule| group_of(rule).kind == kind)
    {
        return;
    }
    out.push_str(kind.heading());

    for (index, rule) in rules.iter().enumerate() {
        if !displayable(rule) {
            continue;
        }
        let group = group_of(rule);
        if group.kind != kind || group_seen(&rules[..index], group) {
            continue;
        }
        write_allowlist_group_line(out, rules, group);
    }
}

fn write_allowlist_group_line(out: &mut String, rules: &[PermissionRule], group: AllowlistRuleGroup<'_>) {
    match group.kind {
        AllowlistDisplayKind::Tool => {
            write!(out, "    {}: ", group.name).expect(WRITE_CANNOT_FAIL);
        }
        _ => out.push_str("    "),
    }

    let mut first = true;
    for rule in rules.iter().filter(|rule| displayable(rule)) {
        if group_of(rule) != group {
            continue;
        }
        if !first {
            out.push_str(", ");
        }
        first = false;
        out.push_str(displayed_pattern(group, rule.pattern.as_str()));
    }
    out.push('\n');
}

fn displayed_pattern<'pattern>(group: AllowlistRuleGroup<'_>, pattern: &'pattern str) -> &'pattern str {
    if group.kind == AllowlistDisplayKind::Tool && pattern == "*" && WORKSPACE_PATH_PERMISSIONS.contains(&group.name) {
        return "workspace";
    }
    pattern
}

fn group_seen(rules: &[PermissionRule], group: AllowlistRuleGroup<'_>) -> bool {
    rules
        .iter()
        .filter(|rule| displayable(rule))
        .any(|rule| group_of(rule) == group)
}

fn group_of(rule: &PermissionRule) -> AllowlistRuleGroup<'_> {
    match rule.permission.as_str() {
        "bash" => AllowlistRuleGroup {
            kind: AllowlistDisplayKind::Command,
            name: "command",
        },
        "url" => AllowlistRuleGroup {
            kind: AllowlistDisplayKind::Url,
            name: "url",
        },
        WEB_FETCH_PERMISSION => AllowlistRuleGroup {
            kind: AllowlistDisplayKind::WebFetchDomain,
            name: "web-fetch-domain",
        },
        permission => AllowlistRuleGroup {
            kind: AllowlistDisplayKind::Tool,
            name: permission,
        },
    }
}

fn displayable(rule: &PermissionRule) -> bool {
    if rule.action != PermissionAction::Allow {
        return false;
    }
    if rule.permission.as_str() == WEB_FETCH_PERMISSION {
        return DomainPattern::is_canonical(rule.pattern.as_str());
    }
    true
}

/// What to tell the person a `/permissions` change did.
#[must_use]
pub fn allowlist_change_notice(verb: &str, target: &AllowlistTarget, scope: &PermissionScope, detail: &str) -> String {
    let mut out = String::new();
    write!(out, "{verb} ").expect(WRITE_CANNOT_FAIL);
    match target.kind {
        AllowlistKind::Command => write!(out, "command: \"{}\"", target.pattern),
        AllowlistKind::Url => write!(out, "url: \"{}\"", target.pattern),
        AllowlistKind::Tool => write!(out, "tool {}: \"{}\"", target.category, target.pattern),
        AllowlistKind::WebFetchDomain => write!(out, "web-fetch-domain: \"{}\"", target.pattern),
    }
    .expect(WRITE_CANNOT_FAIL);
    write!(out, " (scope={})", scope.settings_scope().label()).expect(WRITE_CANNOT_FAIL);
    if !detail.is_empty() {
        write!(out, "; {detail}").expect(WRITE_CANNOT_FAIL);
    }
    out
}

fn trim_blanks(text: &str) -> &str {
    text.trim_matches([' ', '\t'])
}

#[cfg(test)]
mod tests;
