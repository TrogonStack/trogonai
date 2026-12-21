use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use trogon_verification::{
    valid_token,
    wire::{Decision, ProposeClaim, decision::Outcome, fact::Value},
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RepositoryWork {
    project: String,
    report: String,
    manifest: String,
    requirements: u32,
    questions: u32,
    proposals: u32,
}

fn hexadecimal(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

pub(super) fn parse(raw: &str) -> Result<RepositoryWork, &'static str> {
    const INVALID: &str = "expected repository work counts bound to a Git project, report and manifest";
    if !raw.trim_start().starts_with('{') {
        return Err(INVALID);
    }
    let work: RepositoryWork = serde_json::from_str(raw).map_err(|_| INVALID)?;
    let (name, commit) = work.project.rsplit_once('-').ok_or(INVALID)?;
    if !valid_token(name)
        || name.len() > 44
        || !name.starts_with(|c: char| c.is_ascii_lowercase())
        || name.contains('_')
        || work.project.starts_with("rehearsal-")
        || name == "signed-test"
        || !hexadecimal(commit, 40)
        || !hexadecimal(&work.report, 64)
        || !hexadecimal(&work.manifest, 64)
    {
        return Err(INVALID);
    }
    Ok(work)
}

pub(super) fn registration_report(row: &Decision) -> Option<String> {
    let Outcome::Accepted(fact) = row.outcome.as_ref()? else {
        return None;
    };
    let Value::ProjectRegistered(registration) = fact.value.as_ref()? else {
        return None;
    };
    let [pin] = row.pins.as_slice() else {
        return None;
    };
    (row.id == "repo-register"
        && row.project == registration.name
        && row.project.rsplit_once('-')?.1 == registration.source_scope)
        .then(|| pin.digest.clone())
}

impl RepositoryWork {
    pub(super) fn matches(&self, project: &str, report: Option<&str>, claims: &BTreeMap<String, ProposeClaim>) -> bool {
        self.project == project
            && report == Some(self.report.as_str())
            && !claims.is_empty()
            && claims.values().all(|claim| claim.manifest == self.report)
    }
}

#[cfg(test)]
mod tests;
