//! Structured issue templates and validated submissions.
pub use crate::constants::{MAX_FILE_BYTES, MAX_FILES, MAX_UPLOAD_BYTES};
use crate::{
    board::ChannelPath,
    issue::{IssueError, IssueStatus, NewIssue},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactReference {
    pub issue_id: String,
    pub number: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Text(String),
    Choice(String),
    Choices(Vec<String>),
    Artifacts(Vec<ArtifactReference>),
    Uploads(Vec<Upload>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    Text,
    Textarea,
    Select {
        options: Vec<String>,
    },
    MultiSelect {
        options: Vec<String>,
        required_options: BTreeSet<String>,
    },
    Artifacts,
    Upload,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormQuestion {
    pub id: String,
    pub label: String,
    pub description: String,
    pub required: bool,
    pub input: Input,
    pub default: Option<Answer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormElement {
    Instructions(String),
    Question(FormQuestion),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueForm {
    pub id: String,
    pub revision: u64,
    pub name: String,
    pub description: String,
    pub channel: ChannelPath,
    pub default_title: String,
    pub body: String,
    pub labels: BTreeSet<String>,
    pub assignees: BTreeSet<String>,
    pub issue_type: Option<String>,
    pub milestone: Option<String>,
    pub elements: Vec<FormElement>,
    #[serde(default)]
    pub triage: TriageSettings,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rules: Vec<TriageRoutingRule>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageRoutingRule {
    pub id: String,
    pub label: String,
    pub reviewer: String,
}

impl TriageSettings {
    pub fn route(&self, labels: &BTreeSet<String>) -> Option<&TriageRoutingRule> {
        self.enabled
            .then(|| self.rules.iter().find(|rule| labels.contains(&rule.label)))
            .flatten()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    pub form_id: String,
    pub revision: u64,
    pub title: Option<String>,
    pub answers: BTreeMap<String, Answer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upload {
    pub name: String,
    #[serde(with = "binary")]
    pub content: Vec<u8>,
}

pub mod aggregate;
mod binary;
mod proto;

impl Submission {
    pub fn validate_uploads(&self) -> Result<(), IssueError> {
        let mut count = 0;
        let mut total = 0;
        for answer in self.answers.values() {
            if let Answer::Uploads(files) = answer {
                for file in files {
                    count += 1;
                    if file.content.len() > MAX_FILE_BYTES {
                        return Err(IssueError::Invalid("upload exceeds 256 KiB"));
                    }
                    total += file.content.len();
                    if count > MAX_FILES || total > MAX_UPLOAD_BYTES {
                        return Err(IssueError::Invalid("submission exceeds eight files or 512 KiB"));
                    }
                    if file.name.trim().is_empty()
                        || file.name.len() > 255
                        || matches!(file.name.as_str(), "." | "..")
                        || file.name.contains(['/', '\\'])
                        || file.name.chars().any(char::is_control)
                    {
                        return Err(IssueError::Invalid("upload filename"));
                    }
                }
            }
        }
        Ok(())
    }
}

pub struct RenderedIssue {
    pub uploads: Vec<Upload>,
    pub issue: NewIssue,
    pub artifacts: Vec<ArtifactReference>,
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl FormQuestion {
    fn validate_answer(&self, answer: &Answer) -> Result<(), IssueError> {
        let valid = match (&self.input, answer) {
            (Input::Text, Answer::Text(v)) => !v.contains(['\r', '\n']) && (!self.required || !v.trim().is_empty()),
            (Input::Textarea, Answer::Text(v)) => !self.required || !v.trim().is_empty(),
            (Input::Select { options }, Answer::Choice(v)) => options.contains(v),
            (
                Input::MultiSelect {
                    options,
                    required_options,
                },
                Answer::Choices(v),
            ) => {
                let selected: BTreeSet<_> = v.iter().collect();
                selected.len() == v.len()
                    && (!self.required || !v.is_empty())
                    && v.iter().all(|s| options.contains(s))
                    && required_options.iter().all(|s| selected.contains(s))
            }
            (Input::Upload, Answer::Uploads(v)) => !self.required || !v.is_empty(),
            (Input::Artifacts, Answer::Artifacts(v)) => {
                (!self.required || !v.is_empty())
                    && v.iter().all(|a| a.number > 0 && valid_id(&a.issue_id))
                    && v.iter().map(|a| (&a.issue_id, a.number)).collect::<BTreeSet<_>>().len() == v.len()
            }
            _ => false,
        };
        if valid {
            Ok(())
        } else {
            Err(IssueError::Invalid("form answer"))
        }
    }
    fn validate(&self) -> Result<(), IssueError> {
        if !valid_id(&self.id) || self.label.trim().is_empty() || self.label.contains(['\r', '\n']) {
            return Err(IssueError::Invalid("form question"));
        }
        if let Input::Select { options } | Input::MultiSelect { options, .. } = &self.input
            && (options.is_empty()
                || options.iter().any(|s| s.trim().is_empty() || s.contains(['\r', '\n']))
                || options.iter().collect::<BTreeSet<_>>().len() != options.len())
        {
            return Err(IssueError::Invalid("form options"));
        }
        if let Input::MultiSelect {
            options,
            required_options,
        } = &self.input
            && required_options.iter().any(|s| !options.contains(s))
        {
            return Err(IssueError::Invalid("required choice"));
        }
        if let Some(answer) = &self.default {
            if matches!(self.input, Input::Upload) {
                return Err(IssueError::Invalid("upload question default"));
            }
            self.validate_answer(answer)?;
        }
        Ok(())
    }
}

impl IssueForm {
    pub fn validate(&self) -> Result<(), IssueError> {
        if !valid_id(&self.id) || self.name.trim().is_empty() || self.elements.len() > 128 {
            return Err(IssueError::Invalid("issue form"));
        }
        let mut rules = BTreeSet::new();
        for rule in &self.triage.rules {
            if !valid_id(&rule.id)
                || !rules.insert(&rule.id)
                || rule.label.trim().is_empty()
                || rule.label.len() > 256
                || rule.reviewer.trim().is_empty()
                || rule.reviewer.len() > 256
            {
                return Err(IssueError::Invalid("triage routing rule"));
            }
        }
        let mut ids = BTreeSet::new();
        for element in &self.elements {
            if let FormElement::Question(q) = element {
                q.validate()?;
                if !ids.insert(&q.id) {
                    return Err(IssueError::Invalid("duplicate question ID"));
                }
            }
        }
        Ok(())
    }
    pub fn render(&self, board: &str, submission: &Submission) -> Result<RenderedIssue, IssueError> {
        if self.id != submission.form_id || self.revision != submission.revision {
            return Err(IssueError::RevisionConflict);
        }
        submission.validate_uploads()?;
        let mut uploads = Vec::new();
        let mut remaining: BTreeSet<_> = submission.answers.keys().collect();
        let mut sections = Vec::new();
        if !self.body.is_empty() {
            sections.push(self.body.clone());
        }
        let mut artifacts = Vec::new();
        for element in &self.elements {
            let FormElement::Question(question) = element else {
                continue;
            };
            remaining.remove(&question.id);
            let Some(answer) = submission.answers.get(&question.id).or(question.default.as_ref()) else {
                if question.required
                    || matches!(&question.input,Input::MultiSelect{required_options,..} if !required_options.is_empty())
                {
                    return Err(IssueError::Invalid("missing required form response"));
                }
                continue;
            };
            question.validate_answer(answer)?;
            let text = match answer {
                Answer::Text(v) | Answer::Choice(v) => v.clone(),
                Answer::Choices(values) => values.iter().map(|v| format!("- {v}")).collect::<Vec<_>>().join("\n"),
                Answer::Uploads(files) => {
                    uploads.extend(files.iter().cloned());
                    files
                        .iter()
                        .map(|file| file.name.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                }
                Answer::Artifacts(values) => {
                    artifacts.extend(values.iter().cloned());
                    values
                        .iter()
                        .map(|a| {
                            format!(
                                "- [Artifact {}](/v1alpha1/boards/{board}/issues/{}/artifacts/{})",
                                a.number, a.issue_id, a.number
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            };
            if !text.is_empty() {
                sections.push(format!("### {}\n\n{text}", question.label));
            }
        }
        if !remaining.is_empty() {
            return Err(IssueError::Invalid("unknown form question"));
        }
        let issue = NewIssue {
            tenant: Default::default(),
            channel: self.channel.clone(),
            title: submission.title.clone().unwrap_or_else(|| self.default_title.clone()),
            body: sections.join("\n\n"),
            status: IssueStatus::Backlog,
            assignees: self.assignees.clone(),
            labels: self.labels.clone(),
            issue_type: self.issue_type.clone(),
            milestone: self.milestone.clone(),
            fields: Default::default(),
        };
        issue.validate()?;
        Ok(RenderedIssue {
            issue,
            artifacts,
            uploads,
        })
    }
}
