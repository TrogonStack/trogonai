use crate::issue::{FieldValue, IssueError, NewIssue};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogKind {
    Label,
    IssueType,
    Milestone,
    Field,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldRule {
    Text { max_length: Option<u32> },
    Number { minimum: Option<f64>, maximum: Option<f64> },
    Date,
    SingleSelect { options: Vec<String> },
    MultiSelect { options: Vec<String> },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Definition {
    Label { color: String },
    IssueType { color: String },
    Milestone { closed: bool, due_on: Option<String> },
    Field(FieldRule),
}
impl Definition {
    pub fn kind(&self) -> CatalogKind {
        match self {
            Self::Label { .. } => CatalogKind::Label,
            Self::IssueType { .. } => CatalogKind::IssueType,
            Self::Milestone { .. } => CatalogKind::Milestone,
            Self::Field(_) => CatalogKind::Field,
        }
    }
    fn validate(&self) -> Result<(), IssueError> {
        let valid = match self {
            Self::Label { color } | Self::IssueType { color } => {
                color.len() == 6 && color.bytes().all(|c| c.is_ascii_hexdigit())
            }
            Self::Milestone { due_on, .. } => due_on.as_deref().is_none_or(valid_date),
            Self::Field(FieldRule::Text { max_length }) => max_length != &Some(0),
            Self::Field(FieldRule::Number { minimum, maximum }) => {
                minimum.is_none_or(|n| n.is_finite())
                    && maximum.is_none_or(|n| n.is_finite())
                    && minimum.zip(*maximum).is_none_or(|(a, b)| a <= b)
            }
            Self::Field(FieldRule::Date) => true,
            Self::Field(FieldRule::SingleSelect { options } | FieldRule::MultiSelect { options }) => {
                !options.is_empty()
                    && options.iter().all(|s| valid_name(s))
                    && options.iter().collect::<BTreeSet<_>>().len() == options.len()
            }
        };
        if valid {
            Ok(())
        } else {
            Err(IssueError::Invalid("catalog definition"))
        }
    }
}
pub(crate) fn valid_date(text: &str) -> bool {
    text.len() == 10 && chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()
}
fn valid_name(text: &str) -> bool {
    !text.is_empty() && text == text.trim() && text.len() <= 256
}
impl FieldRule {
    fn accepts(&self, value: &FieldValue) -> bool {
        match (self, value) {
            (Self::Text { max_length }, FieldValue::Text(text)) => {
                max_length.is_none_or(|max| text.chars().count() <= max as usize)
            }
            (Self::Number { minimum, maximum }, FieldValue::Number(n)) => {
                n.is_finite() && minimum.is_none_or(|min| *n >= min) && maximum.is_none_or(|max| *n <= max)
            }
            (Self::Date, FieldValue::Date(value)) => valid_date(value),
            (Self::SingleSelect { options }, FieldValue::SingleSelect(value)) => options.contains(value),
            (Self::MultiSelect { options }, FieldValue::MultiSelect(values)) => {
                !values.is_empty() && values.iter().all(|v| options.contains(v))
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub definition: Definition,
    pub revision: u64,
}
impl CatalogEntry {
    pub fn validate(&self) -> Result<(), IssueError> {
        if !valid_name(&self.name)
            || self.id.is_empty()
            || self.id.len() > 128
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(IssueError::Invalid("catalog ID or name"));
        }
        if self.description.len() > 4096 {
            return Err(IssueError::Invalid("catalog description"));
        }
        self.definition.validate()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Catalog {
    pub entries: BTreeMap<String, CatalogEntry>,
    pub managed: BTreeSet<CatalogKind>,
    // Preserve the last revision through deletion so a stale edit cannot recreate an entry.
    pub revisions: BTreeMap<String, u64>,
}
impl Catalog {
    pub fn validate_issue(&self, data: &NewIssue, previous: Option<&NewIssue>) -> Result<(), IssueError> {
        let known = |kind, name: &str| {
            !self.managed.contains(&kind)
                || self
                    .entries
                    .values()
                    .any(|e| e.definition.kind() == kind && e.name == name)
        };
        for label in &data.labels {
            if !known(CatalogKind::Label, label) && !previous.is_some_and(|p| p.labels.contains(label)) {
                return Err(IssueError::Invalid("unknown issue label"));
            }
        }
        for (kind, value, old) in [
            (
                CatalogKind::IssueType,
                data.issue_type.as_ref(),
                previous.and_then(|p| p.issue_type.as_ref()),
            ),
            (
                CatalogKind::Milestone,
                data.milestone.as_ref(),
                previous.and_then(|p| p.milestone.as_ref()),
            ),
        ] {
            if let Some(value) = value
                && !known(kind, value)
                && Some(value) != old
            {
                return Err(IssueError::Invalid("unknown issue type or milestone"));
            }
        }
        for (name, v) in &data.fields {
            let field = self
                .entries
                .values()
                .find(|e| e.definition.kind() == CatalogKind::Field && e.name == *name);
            match field.map(|f| &f.definition) {
                Some(Definition::Field(rule)) if !rule.accepts(v) => {
                    return Err(IssueError::Invalid("issue field value violates definition"));
                }
                None if self.managed.contains(&CatalogKind::Field)
                    && previous.and_then(|p| p.fields.get(name)) != Some(v) =>
                {
                    return Err(IssueError::Invalid("unknown issue field"));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

pub fn migrate(data: &mut NewIssue, old: &CatalogEntry, new: Option<&CatalogEntry>) -> Result<bool, IssueError> {
    let replacement = new.map(|n| n.name.as_str());
    let mut converted = false;
    if matches!(&old.definition, Definition::Field(FieldRule::SingleSelect { .. }))
        && new.is_some_and(|n| matches!(&n.definition, Definition::Field(FieldRule::MultiSelect { .. })))
        && let Some(value) = data.fields.get_mut(&old.name)
        && let FieldValue::SingleSelect(option) = value
    {
        *value = FieldValue::MultiSelect([std::mem::take(option)].into());
        converted = true;
    }
    if replacement == Some(old.name.as_str()) {
        return Ok(converted);
    }
    match old.definition.kind() {
        CatalogKind::Label if data.labels.remove(&old.name) => {
            if let Some(name) = replacement {
                data.labels.insert(name.into());
            }
        }
        CatalogKind::IssueType if data.issue_type.as_ref() == Some(&old.name) => {
            data.issue_type = replacement.map(str::to_owned);
        }
        CatalogKind::Milestone if data.milestone.as_ref() == Some(&old.name) => {
            data.milestone = replacement.map(str::to_owned);
        }
        CatalogKind::Field => {
            let Some(value) = data.fields.remove(&old.name) else {
                return Ok(false);
            };
            if let Some(name) = replacement
                && data.fields.insert(name.into(), value).is_some()
            {
                return Err(IssueError::Invalid("field rename would overwrite a value"));
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
