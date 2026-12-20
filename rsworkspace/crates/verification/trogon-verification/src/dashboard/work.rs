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
mod tests {
    use super::*;
    use serde_json::json;
    use trogon_verification::wire::{Fact, ObjectPin, RegisterProject};

    fn input() -> serde_json::Value {
        json!({
            "project": format!("repo-test-{}", "a".repeat(40)),
            "report": "b".repeat(64),
            "manifest": "c".repeat(64),
            "requirements": 2, "questions": 0, "proposals": 4
        })
    }

    #[test]
    fn accepts_only_public_counts_and_canonical_identities() -> anyhow::Result<()> {
        let work = parse(&input().to_string()).map_err(anyhow::Error::msg)?;
        assert_eq!(serde_json::to_value(work)?, input());
        for (field, value) in [
            ("project", json!("repo-test")),
            ("project", json!(format!("signed-test-{}", "a".repeat(40)))),
            ("project", json!(format!("bad_name-{}", "a".repeat(40)))),
            ("project", json!(format!("repo-{}", "D".repeat(40)))),
            ("report", json!("a".repeat(63))),
            ("manifest", json!("F".repeat(64))),
            ("questions", json!(-1)),
            ("requirements", json!(true)),
            ("proposals", json!(4294967296_u64)),
            ("text", json!("question")),
        ] {
            let mut candidate = input();
            candidate[field] = value;
            assert!(parse(&candidate.to_string()).is_err());
        }
        let mut missing = input();
        missing
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("expected object"))?
            .remove("manifest");
        assert!(parse(&missing.to_string()).is_err());
        Ok(())
    }

    #[test]
    fn counts_follow_only_the_registered_report_and_current_claims() -> anyhow::Result<()> {
        let work = parse(&input().to_string()).map_err(anyhow::Error::msg)?;
        let mut row = Decision {
            id: "repo-register".into(),
            project: work.project.clone(),
            outcome: Some(Outcome::Accepted(Box::new(Fact {
                value: Some(Value::ProjectRegistered(RegisterProject {
                    name: work.project.clone(),
                    source_scope: "a".repeat(40),
                    policy: "policy".into(),
                })),
            }))),
            pins: vec![ObjectPin {
                digest: work.report.clone(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let registered = registration_report(&row);
        let report = registered.as_deref();
        let mut claims = BTreeMap::new();
        assert!(!work.matches(&row.project, report, &claims));
        let claim = |manifest: &str| ProposeClaim {
            manifest: manifest.into(),
            ..Default::default()
        };
        claims.insert("removal".into(), claim(&work.report));
        assert!(work.matches(&row.project, report, &claims));
        assert!(!work.matches("other", report, &claims));
        assert!(!work.matches(&row.project, None, &claims));
        assert!(!work.matches(&row.project, Some(&work.manifest), &claims));
        claims.insert("journal".into(), claim(&work.manifest));
        assert!(!work.matches(&row.project, report, &claims));
        row.id = "wf-register".into();
        assert!(registration_report(&row).is_none());
        row.id = "repo-register".into();
        row.pins.push(ObjectPin::default());
        assert!(registration_report(&row).is_none());
        Ok(())
    }
}
