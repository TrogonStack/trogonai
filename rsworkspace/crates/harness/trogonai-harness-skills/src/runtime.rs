//! What a session knows about its own skills.
//!
//! The picker is kept here rather than beside the composer because what it can
//! show is decided by the catalog, so a reload that shrinks the catalog has to
//! move the selection in the same step that shrinks it.

use std::path::{Path, PathBuf};

use trogonai_harness_config::context_limits::Limits;
use trogonai_harness_types::Span;
use trogonai_harness_types::list_window::MenuStep;

use crate::diagnostic::{SkillDiagnostic, SkillDiagnosticScope, diagnostic_summary};
use crate::menu::{MentionCompletion, MenuOrigin, SkillMenu, mention_menu_open};
use crate::prompt_section::{PromptSection, build_prompt_section};
use crate::skill::Skill;

/// A session's skills, and the picker onto them.
#[derive(Debug, Default)]
pub struct SkillRuntime {
    directory: Option<PathBuf>,
    skills: Vec<Skill>,
    diagnostics: Vec<SkillDiagnostic>,
    menu: SkillMenu,
}

impl SkillRuntime {
    /// A session that has not discovered anything yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Everything the last discovery found, in catalog order.
    #[must_use]
    pub fn skills(&self) -> &[Skill] {
        &self.skills
    }

    /// What the last discovery could not read.
    #[must_use]
    pub fn diagnostics(&self) -> &[SkillDiagnostic] {
        &self.diagnostics
    }

    /// The workspace directory the last discovery ran against.
    #[must_use]
    pub fn directory(&self) -> Option<&Path> {
        self.directory.as_deref()
    }

    /// The picker, for a caller drawing it.
    #[must_use]
    pub const fn menu(&self) -> &SkillMenu {
        &self.menu
    }

    /// Takes the result of a discovery, selection and all.
    ///
    /// The picker is clamped rather than closed, because a reload triggered by
    /// something the person did elsewhere should not take the picker out from
    /// under them; a reload that removed the selected row moves the selection
    /// instead.
    pub fn replace_loaded(
        &mut self,
        directory: Option<PathBuf>,
        skills: Vec<Skill>,
        diagnostics: Vec<SkillDiagnostic>,
    ) {
        self.directory = directory;
        self.skills = skills;
        self.diagnostics = diagnostics;
        self.menu.clamp(&self.skills);
    }

    /// Opens the picker on the whole catalog.
    pub fn open_menu(&mut self) {
        self.menu.open(&self.skills);
    }

    /// Opens the picker already narrowed by what the person typed.
    pub fn open_menu_with_query(&mut self, origin: MenuOrigin, target: Option<Span>, query: &str) {
        self.menu.open_with_query(&self.skills, origin, target, query);
    }

    /// Opens the picker with one named skill selected.
    ///
    /// Answers `false` when the name matches nothing, or matches more than one
    /// skill, because a name that two roots both answer to does not say which
    /// of them the person meant.
    pub fn open_menu_focused_by_name(&mut self, name: &str) -> bool {
        self.menu.open_focused_by_name(&self.skills, name)
    }

    /// Closes the picker.
    pub fn close_menu(&mut self) {
        self.menu.close();
    }

    /// Moves the selection by rows.
    pub fn move_menu_selection(&mut self, delta: i32) -> bool {
        self.menu.move_selection(&self.skills, delta)
    }

    /// Moves the selection by pages of the given height.
    pub fn move_menu_selection_visible_rows(&mut self, delta: i32, visible_rows: u16) -> bool {
        self.menu.move_selection_visible_rows(&self.skills, delta, visible_rows)
    }

    /// Moves to the next or previous set of roots.
    pub fn move_menu_source_filter(&mut self, step: MenuStep) -> bool {
        self.menu.move_source_filter(&self.skills, step)
    }

    /// The skill accepting the picker would choose.
    #[must_use]
    pub fn selected_menu_skill(&self) -> Option<&Skill> {
        self.menu.selected_skill(&self.skills)
    }

    /// Narrows the picker to what was typed.
    pub fn set_menu_query(&mut self, query: &str) {
        self.menu.set_query(query);
        self.menu.clamp(&self.skills);
    }

    /// Whether the picker should be drawn.
    ///
    /// A command picker stays visible even when the query matches nothing. A
    /// mention picker hides itself in that case, because an empty list under a
    /// half-typed sigil is noise rather than help.
    #[must_use]
    pub fn menu_visible(&self) -> bool {
        if !self.menu.is_active() {
            return false;
        }
        if !self.menu.origin().is_mention() {
            return true;
        }
        mention_menu_open(&self.skills, self.menu.source_filter(), self.menu.query())
    }

    /// Keeps a mention's query and replacement range aligned with composer edits.
    pub fn reconcile_mention_query(&mut self, text: &str, cursor: usize) {
        if !self.menu.is_active() || !self.menu.origin().is_mention() {
            return;
        }
        let Some(target) = self.menu.target() else {
            return;
        };
        let query_start = target.start().saturating_add(1);
        let query = text.get(query_start..cursor).filter(|query| {
            text.as_bytes().get(target.start()) == Some(&b'$') && !query.chars().any(char::is_whitespace)
        });
        let Some(query) = query else {
            self.close_menu();
            return;
        };
        self.set_menu_query(query);
        self.menu.set_target(Span::new(target.start(), cursor));
    }

    /// The visible mention selection, including its current replacement identity.
    #[must_use]
    pub fn mention_completion(&self) -> Option<MentionCompletion> {
        if !self.menu.origin().is_mention() || !self.menu_visible() {
            return None;
        }
        let skill = self.selected_menu_skill()?;
        Some(MentionCompletion {
            target: self.menu.target()?,
            query: self.menu.query().to_owned(),
            skill: skill.clone(),
            display_source: crate::skill::display_source(&self.skills, skill),
        })
    }

    /// The catalog section for the system prompt, marked with what is missing.
    ///
    /// A model reading a catalog cannot tell an empty root from a root that
    /// failed to open, so a section built over an incomplete discovery carries
    /// a machine-readable marker saying how much it is missing. The counts are
    /// of diagnostics rather than of skills, because a root that could not be
    /// read is a root whose skill count nobody knows.
    #[must_use]
    pub fn bounded_prompt_section(&self, limits: &Limits, trace_log_path: Option<&Path>) -> PromptSection {
        let mut section = build_prompt_section(&self.skills, limits);
        if self.diagnostics.is_empty() {
            return section;
        }

        let mut skipped_candidates = 0usize;
        let mut incomplete_roots = 0usize;
        for diagnostic in &self.diagnostics {
            match diagnostic.scope {
                SkillDiagnosticScope::Candidate => skipped_candidates += 1,
                SkillDiagnosticScope::Root => incomplete_roots += 1,
            }
        }
        let missing = if incomplete_roots > 0 { "unknown" } else { "0" };
        section.text = format!(
            "<skill_discovery_warning skipped_candidate_count=\"{skipped_candidates}\" \
             incomplete_root_count=\"{incomplete_roots}\" \
             missing_from_incomplete_roots=\"{missing}\" />\n{}",
            section.text
        );
        section.diagnostic_notice = diagnostic_summary(&self.diagnostics, trace_log_path);
        section
    }
}

#[cfg(test)]
mod tests;
