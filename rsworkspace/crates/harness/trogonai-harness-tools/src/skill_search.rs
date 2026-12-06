//! Ranked skill search for capability discovery.

use std::fmt::Write as _;

use serde_json::Value;
use trogonai_harness_skills::{Skill, SkillDiagnostic, diagnostic_summary};
use trogonai_harness_text::{ModelText, prefix_by_bytes};
use trogonai_harness_tooling::capability_retrieval::{self, Document, Domain, Match, Request, RetrieveError};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::model_output::prepare_with_truncation;
use trogonai_harness_types::ToolName;

mod constants;
use constants::TOOL;

/// Why a projected skill search page could not be stabilized.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkillSearchError {
    /// The output cap could not fit even one entry.
    #[error("skill search result limit too small")]
    ResultLimitTooSmall,
    /// Retrieval failed internally.
    #[error("{0}")]
    Retrieve(#[from] RetrieveError),
}

enum ProjectionCheck {
    Valid,
    Invalid,
    IdentityChanged(usize),
}

/// Searches visible skills and returns projection-stable JSON.
pub async fn search_request(
    skills: &[Skill],
    diagnostics: &[SkillDiagnostic],
    request: &Request<'_>,
    description_limit: usize,
    max_bytes: usize,
) -> Result<(String, Option<String>), SkillSearchError> {
    let notice = report_diagnostics(diagnostics);
    let output = render_projected_search(request, skills, description_limit, max_bytes)?;
    Ok((output, notice))
}

fn report_diagnostics(diagnostics: &[SkillDiagnostic]) -> Option<String> {
    diagnostic_summary(diagnostics, None)
}

fn render_projected_search(
    request: &Request<'_>,
    skills: &[Skill],
    description_limit: usize,
    max_bytes: usize,
) -> Result<String, SkillSearchError> {
    let mut documents = Vec::new();
    let mut document_skills: Vec<&Skill> = Vec::new();
    for skill in skills {
        if !projection_preserves_identity(skill.name().as_str().as_bytes())
            || !projection_preserves_identity(skill.path().as_os_str().as_encoded_bytes())
        {
            continue;
        }
        documents.push(Document::new(
            [skill.name().as_str(), ""],
            skill.path().to_string_lossy().as_ref(),
            [skill.name().as_str(), "", "", ""],
            &[],
            [skill.description(), "", ""],
        ));
        document_skills.push(skill);
    }

    let page = capability_retrieval::retrieve(request, Domain::Skill, &documents)?;
    let mut retained_count = page.matches.len();

    loop {
        let next_cursor = page.cursor_after(retained_count)?;
        let raw = render_raw_search(
            &page.matches[..retained_count],
            &document_skills,
            description_limit,
            page.total_matches,
            next_cursor.as_deref(),
        )?;
        let tool = ToolName::new(TOOL).expect("static tool name");
        let projected = prepare_with_truncation(&tool, &raw, OutputLimit { max_bytes });
        let check = check_projection(
            projected.as_str(),
            &page.matches[..retained_count],
            &document_skills,
            page.total_matches,
            next_cursor.as_deref(),
        )?;
        match check {
            ProjectionCheck::Valid => {
                let second = prepare_with_truncation(&tool, projected.as_str(), OutputLimit { max_bytes });
                if projected.as_str() == second.as_str() {
                    return Ok(projected.text.clone());
                }
            }
            ProjectionCheck::Invalid | ProjectionCheck::IdentityChanged(_) => {}
        }
        retained_count = match check {
            ProjectionCheck::IdentityChanged(index) => index,
            ProjectionCheck::Valid | ProjectionCheck::Invalid => {
                if retained_count > 0 {
                    retained_count - 1
                } else {
                    return Err(SkillSearchError::ResultLimitTooSmall);
                }
            }
        };
    }
}

fn render_raw_search(
    matches: &[Match],
    skills: &[&Skill],
    description_limit: usize,
    total_matches: usize,
    next_cursor: Option<&str>,
) -> Result<String, SkillSearchError> {
    let mut out = String::new();
    out.push_str("{\"skills\":[");
    for (index, matched) in matches.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let skill = skills[matched.document_index];
        let description_end = prefix_by_bytes(skill.description(), description_limit).len();
        write!(
            out,
            "{{\"name\":{},\"description\":{},\"location\":{}}}",
            json_string(skill.name().as_str()),
            json_string(&skill.description()[..description_end]),
            json_string(&skill.path().to_string_lossy()),
        )
        .map_err(|_| SkillSearchError::ResultLimitTooSmall)?;
    }
    write!(
        out,
        "],\"count\":{},\"total_matches\":{},\"more_available\":{},\"next_cursor\":",
        matches.len(),
        total_matches,
        next_cursor.is_some()
    )
    .map_err(|_| SkillSearchError::ResultLimitTooSmall)?;
    let cursor = next_cursor.map(Value::from).unwrap_or(Value::Null);
    write!(out, "{cursor}}}").map_err(|_| SkillSearchError::ResultLimitTooSmall)?;
    Ok(out)
}

fn check_projection(
    projected: &str,
    matches: &[Match],
    skills: &[&Skill],
    total_matches: usize,
    next_cursor: Option<&str>,
) -> Result<ProjectionCheck, SkillSearchError> {
    let parsed: Value = match serde_json::from_str(projected) {
        Ok(value) => value,
        Err(_) => return Ok(ProjectionCheck::Invalid),
    };
    let Some(object) = parsed.as_object() else {
        return Ok(ProjectionCheck::Invalid);
    };
    let Some(skills_value) = object.get("skills").and_then(Value::as_array) else {
        return Ok(ProjectionCheck::Invalid);
    };
    let Some(count) = object.get("count").and_then(Value::as_i64) else {
        return Ok(ProjectionCheck::Invalid);
    };
    let Some(total) = object.get("total_matches").and_then(Value::as_i64) else {
        return Ok(ProjectionCheck::Invalid);
    };
    let Some(more) = object.get("more_available").and_then(Value::as_bool) else {
        return Ok(ProjectionCheck::Invalid);
    };
    let cursor_value = object.get("next_cursor");
    if count < 0 || total < 0 || more != next_cursor.is_some() || skills_value.len() != matches.len() {
        return Ok(ProjectionCheck::Invalid);
    }
    let count = usize::try_from(count).map_err(|_| SkillSearchError::ResultLimitTooSmall)?;
    let total = usize::try_from(total).map_err(|_| SkillSearchError::ResultLimitTooSmall)?;
    if count != matches.len() || total != total_matches {
        return Ok(ProjectionCheck::Invalid);
    }
    if let Some(expected) = next_cursor {
        if cursor_value.and_then(Value::as_str) != Some(expected) {
            return Ok(ProjectionCheck::Invalid);
        }
    } else if cursor_value != Some(&Value::Null) {
        return Ok(ProjectionCheck::Invalid);
    }

    for (index, (value, matched)) in skills_value.iter().zip(matches).enumerate() {
        let Some(entry) = value.as_object() else {
            return Ok(ProjectionCheck::Invalid);
        };
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            return Ok(ProjectionCheck::Invalid);
        };
        let Some(location) = entry.get("location").and_then(Value::as_str) else {
            return Ok(ProjectionCheck::Invalid);
        };
        let skill = skills[matched.document_index];
        if name != skill.name().as_str() || location != skill.path().to_string_lossy() {
            return Ok(ProjectionCheck::IdentityChanged(index));
        }
    }
    Ok(ProjectionCheck::Valid)
}

fn projection_preserves_identity(raw: &[u8]) -> bool {
    let sanitized = ModelText::from_bytes(raw);
    raw == sanitized.as_str().as_bytes()
}

/// Empty skill search JSON when skills are out of scope.
#[must_use]
pub fn empty_skill_output() -> String {
    "{\"skills\":[],\"count\":0,\"total_matches\":0,\"more_available\":false,\"next_cursor\":null}".to_owned()
}

/// `text` as the JSON string that carries it.
fn json_string(text: &str) -> Value {
    Value::String(text.to_owned())
}

#[cfg(test)]
mod tests;
