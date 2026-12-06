//! The human-readable listing of what skills are visible.

use std::fmt::Write as _;

use crate::WRITE_CANNOT_FAIL;
use crate::skill::{Skill, SkillGroup};

/// How the listing marks up a source label.
///
/// The label is the only styled part: a name or a description dimmed along with
/// it would read as unavailable rather than as an aside.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SkillSummaryStyles<'a> {
    /// Emitted before the bracketed source label.
    pub source_label_style: &'a str,
    /// Emitted after the bracketed source label.
    pub reset_style: &'a str,
}

/// The unstyled listing.
#[must_use]
pub fn list_skills_summary(skills: &[Skill]) -> String {
    list_skills_summary_styled(skills, SkillSummaryStyles::default())
}

/// The listing, with the source labels marked up by `styles`.
#[must_use]
pub fn list_skills_summary_styled(skills: &[Skill], styles: SkillSummaryStyles<'_>) -> String {
    if skills.is_empty() {
        return "No skills available.\n".to_owned();
    }

    let mut out = String::new();
    writeln!(out, "Visible skills ({}):", skills.len()).expect(WRITE_CANNOT_FAIL);
    for group in SkillGroup::ALL {
        let count = skills.iter().filter(|skill| skill.source().group() == group).count();
        if count == 0 {
            continue;
        }

        writeln!(out, "\n{} ({count}):", group.label()).expect(WRITE_CANNOT_FAIL);
        for skill in skills.iter().filter(|skill| skill.source().group() == group) {
            if skill.description().is_empty() {
                write!(out, "  - {} ", skill.name()).expect(WRITE_CANNOT_FAIL);
            } else {
                write!(out, "  - {}: {} ", skill.name(), skill.description()).expect(WRITE_CANNOT_FAIL);
            }
            write_styled_source_label(&mut out, styles, skill.source().label());
            out.push('\n');
        }
    }
    out
}

fn write_styled_source_label(out: &mut String, styles: SkillSummaryStyles<'_>, label: &str) {
    if styles.source_label_style.is_empty() {
        write!(out, "[{label}]").expect(WRITE_CANNOT_FAIL);
        return;
    }
    write!(out, "{}[{label}]{}", styles.source_label_style, styles.reset_style).expect(WRITE_CANNOT_FAIL);
}

#[cfg(test)]
mod tests;
