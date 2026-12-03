mod starter;

use crate::issue::{FieldValue, IssueError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    #[default]
    Restricted,
    Public,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionDefinition {
    pub id: String,
    pub name: String,
    pub description: String,
    pub color: String,
    pub retired: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Text,
    Number,
    Date,
    SingleSelect(Vec<OptionDefinition>),
    MultiSelect(Vec<OptionDefinition>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefinitionKind {
    IssueType {
        color: String,
    },
    Field {
        kind: FieldKind,
        visibility: Visibility,
        pinned_types: BTreeSet<String>,
        pin_untyped: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Definition {
    pub id: String,
    pub name: String,
    pub description: String,
    pub revision: u64,
    pub retired: bool,
    pub kind: DefinitionKind,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Assignments {
    pub issue_type: Option<String>,
    pub fields: BTreeMap<String, FieldValue>,
    #[serde(skip)]
    pub type_name: Option<String>,
    #[serde(skip)]
    pub field_names: BTreeMap<String, String>,
    #[serde(skip)]
    pub option_names: BTreeMap<String, String>,
    #[serde(skip)]
    pub selected_options: BTreeMap<String, Vec<OptionDefinition>>,
    #[serde(skip)]
    pub pinned_fields: BTreeSet<String>,
}
impl Assignments {
    pub fn empty(&self) -> bool {
        self.issue_type.is_none() && self.fields.is_empty()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Catalog {
    pub entries: BTreeMap<String, Definition>,
    revisions: BTreeMap<String, u64>,
    removed_options: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DefinitionEvent {
    pub id: String,
    pub revision: u64,
    pub definition: Option<Definition>,
}

fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
fn name(s: &str) -> bool {
    s == s.trim() && !s.is_empty() && s.len() <= 256
}
fn color(s: &str) -> bool {
    s.len() == 6 && s.bytes().all(|c| c.is_ascii_hexdigit())
}
impl Definition {
    fn options(&self) -> &[OptionDefinition] {
        match &self.kind {
            DefinitionKind::Field {
                kind: FieldKind::SingleSelect(options) | FieldKind::MultiSelect(options),
                ..
            } => options,
            _ => &[],
        }
    }
    fn accepts_kind(&self, next: &DefinitionKind) -> bool {
        match (&self.kind, next) {
            (DefinitionKind::IssueType { .. }, DefinitionKind::IssueType { .. }) => true,
            (DefinitionKind::Field { kind: from, .. }, DefinitionKind::Field { kind: to, .. }) => {
                std::mem::discriminant(from) == std::mem::discriminant(to)
                    || matches!((from, to), (FieldKind::SingleSelect(_), FieldKind::MultiSelect(_)))
            }
            _ => false,
        }
    }
}

impl Catalog {
    pub fn edit(&self, id: &str, expected: u64, definition: Option<Definition>) -> Result<DefinitionEvent, IssueError> {
        if !valid_id(id) {
            return Err(IssueError::Invalid("tenant definition ID"));
        }
        let revision = self.revisions.get(id).copied().unwrap_or_default();
        if expected != revision {
            return Err(IssueError::RevisionConflict);
        }
        let current = self.entries.get(id);
        if current.is_none() && (definition.is_none() || revision != 0) {
            return Err(IssueError::Missing);
        }
        let next = revision
            .checked_add(1)
            .ok_or(IssueError::Invalid("definition revision overflow"))?;
        let mut definition = definition;
        if let Some(value) = &mut definition {
            if value.id != id
                || !name(&value.name)
                || value.description.len() > 4096
                || current.is_some_and(|old| !old.accepts_kind(&value.kind))
            {
                return Err(IssueError::Invalid("definition identity, name or kind"));
            }
            let is_type = matches!(value.kind, DefinitionKind::IssueType { .. });
            if self.entries.values().any(|other| {
                other.id != id
                    && matches!(other.kind, DefinitionKind::IssueType { .. }) == is_type
                    && other.name.eq_ignore_ascii_case(&value.name)
            }) {
                return Err(IssueError::Invalid("duplicate tenant definition name"));
            }
            match &value.kind {
                DefinitionKind::IssueType { color: c } if !color(c) => {
                    return Err(IssueError::Invalid("issue type color"));
                }
                DefinitionKind::Field { pinned_types, kind, .. } => {
                    if pinned_types.iter().any(|id| {
                        !self
                            .entries
                            .get(id)
                            .is_some_and(|d| matches!(d.kind, DefinitionKind::IssueType { .. }))
                    }) {
                        return Err(IssueError::Invalid("unknown pinned type"));
                    }
                    if let FieldKind::SingleSelect(options) | FieldKind::MultiSelect(options) = kind {
                        let mut ids = BTreeSet::new();
                        let mut names = BTreeSet::new();
                        if options.is_empty()
                            || options.len() > 100
                            || options.iter().any(|o| {
                                !valid_id(&o.id)
                                    || !name(&o.name)
                                    || !color(&o.color)
                                    || o.description.len() > 4096
                                    || !ids.insert(&o.id)
                                    || !names.insert(o.name.to_lowercase())
                                    || self.removed_options.get(id).is_some_and(|gone| gone.contains(&o.id))
                            })
                        {
                            return Err(IssueError::Invalid("invalid or previously removed selection option"));
                        }
                    }
                }
                _ => {}
            }
            value.revision = next;
        }
        Ok(DefinitionEvent {
            id: id.into(),
            revision: next,
            definition,
        })
    }

    pub fn apply(&mut self, event: &DefinitionEvent) -> Result<(), IssueError> {
        let old = self.entries.remove(&event.id);
        if let Some(value) = &event.definition {
            if let Some(old) = old {
                let kept: BTreeSet<_> = value.options().iter().map(|o| &o.id).collect();
                self.removed_options.entry(event.id.clone()).or_default().extend(
                    old.options()
                        .iter()
                        .filter(|o| !kept.contains(&o.id))
                        .map(|o| o.id.clone()),
                );
            }
            self.entries.insert(event.id.clone(), value.clone());
        } else if old.is_some_and(|d| matches!(d.kind, DefinitionKind::IssueType { .. })) {
            for field in self.entries.values_mut() {
                if let DefinitionKind::Field { pinned_types, .. } = &mut field.kind
                    && pinned_types.remove(&event.id)
                {
                    field.revision = field
                        .revision
                        .checked_add(1)
                        .ok_or(IssueError::Invalid("definition revision overflow"))?;
                    self.revisions.insert(field.id.clone(), field.revision);
                }
            }
        }
        self.revisions.insert(event.id.clone(), event.revision);
        Ok(())
    }

    pub fn check_type(&self, id: &str) -> Result<(), IssueError> {
        if self
            .entries
            .get(id)
            .is_some_and(|d| !d.retired && matches!(d.kind, DefinitionKind::IssueType { .. }))
        {
            Ok(())
        } else {
            Err(IssueError::Invalid("unknown or disabled tenant issue type"))
        }
    }

    pub fn check_field(&self, id: &str, value: &FieldValue) -> Result<(), IssueError> {
        self.check_field_update(id, value, None)
    }
    pub fn check_field_update(
        &self,
        id: &str,
        value: &FieldValue,
        previous: Option<&FieldValue>,
    ) -> Result<(), IssueError> {
        let d = self
            .entries
            .get(id)
            .filter(|d| !d.retired)
            .ok_or(IssueError::Invalid("unknown or retired tenant field"))?;
        let valid = match (&d.kind, value) {
            (
                DefinitionKind::Field {
                    kind: FieldKind::Text, ..
                },
                FieldValue::Text(v),
            ) => v.len() <= 256 * 1024,
            (
                DefinitionKind::Field {
                    kind: FieldKind::Number,
                    ..
                },
                FieldValue::Number(v),
            ) => v.is_finite(),
            (
                DefinitionKind::Field {
                    kind: FieldKind::Date, ..
                },
                FieldValue::Date(v),
            ) => crate::issue_catalog::valid_date(v),
            (
                DefinitionKind::Field {
                    kind: FieldKind::SingleSelect(options),
                    ..
                },
                FieldValue::SingleSelect(id),
            ) => options.iter().any(|o| o.id == *id && !o.retired),
            (
                DefinitionKind::Field {
                    kind: FieldKind::MultiSelect(options),
                    ..
                },
                FieldValue::MultiSelect(ids),
            ) => {
                !ids.is_empty()
                    && ids.len() <= options.len()
                    && ids.iter().all(|id| {
                        options.iter().any(|o| {
                            o.id == *id && (!o.retired || previous.is_some_and(|prior| prior.contains_option(id)))
                        })
                    })
            }
            _ => false,
        };
        if valid {
            Ok(())
        } else {
            Err(IssueError::Invalid("tenant field value or option"))
        }
    }

    pub fn present(&self, values: &mut Assignments, has_local_type: bool) {
        let had_type = values
            .issue_type
            .as_ref()
            .is_some_and(|id| self.entries.contains_key(id));
        if let Some(id) = values.issue_type.as_ref() {
            if let Some(d) = self
                .entries
                .get(id)
                .filter(|d| !d.retired && matches!(d.kind, DefinitionKind::IssueType { .. }))
            {
                values.type_name = Some(d.name.clone());
            } else {
                values.issue_type = None;
                values.type_name = None;
            }
        }
        values.pinned_fields.clear();
        values.field_names.clear();
        values.option_names.clear();
        values.selected_options.clear();
        values.fields.retain(|id, value| {
            let Some(d) = self.entries.get(id).filter(|d| !d.retired) else {
                return false;
            };
            let DefinitionKind::Field { kind, .. } = &d.kind else {
                return false;
            };
            if let FieldKind::MultiSelect(options) = kind {
                let selected: Vec<_> = options
                    .iter()
                    .filter(|o| value.contains_option(&o.id))
                    .cloned()
                    .collect();
                if selected.is_empty() {
                    return false;
                }
                *value = FieldValue::MultiSelect(selected.iter().map(|o| o.id.clone()).collect());
                values.selected_options.insert(id.clone(), selected);
            } else if let (FieldKind::SingleSelect(options), FieldValue::SingleSelect(choice)) = (kind, value) {
                let Some(option) = options.iter().find(|o| &o.id == choice) else {
                    return false;
                };
                values.option_names.insert(id.clone(), option.name.clone());
            }
            values.field_names.insert(id.clone(), d.name.clone());
            true
        });
        for d in self.entries.values().filter(|d| !d.retired) {
            if let DefinitionKind::Field {
                pinned_types,
                pin_untyped,
                ..
            } = &d.kind
                && (values.issue_type.as_ref().is_some_and(|id| pinned_types.contains(id))
                    || (*pin_untyped && !has_local_type && !had_type))
            {
                values.pinned_fields.insert(d.id.clone());
                values.field_names.insert(d.id.clone(), d.name.clone());
            }
        }
    }
}
