mod starter;
use crate::field_value::valid_date;
pub use crate::{
    assignments::Assignments,
    definition_id::{valid_definition_id, valid_option_id},
    option_definition::OptionDefinition,
};
pub use constants::{STARTER_ALREADY_INITIALIZED, TENANT_DEFINITIONS_STREAM_ID};

use crate::issue::{FieldValue, IssueError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_board_coordination_proto::tenants::{TenantDefinitionsEventCase, state_v1, v1};
use v1::__buffa::oneof::definition::Kind as DefinitionKindProto;
use v1::__buffa::oneof::field_kind::Kind as FieldKindProto;

pub mod constants;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    #[default]
    Restricted,
    Public,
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(try_from = "state_v1::TenantDefinitionsStateSnapshot")]
pub struct TenantDefinitionsState {
    catalog: Catalog,
    starter_initialized: bool,
}

impl TenantDefinitionsState {
    pub fn into_catalog(self) -> Catalog {
        self.catalog
    }

    pub fn starter_initialized(&self) -> bool {
        self.starter_initialized
    }

    fn snapshot(&self) -> state_v1::TenantDefinitionsStateSnapshot {
        state_v1::TenantDefinitionsStateSnapshot {
            starter_initialized: self.starter_initialized,
            ..state_v1::TenantDefinitionsStateSnapshot::from(&self.catalog)
        }
    }
}

impl Serialize for TenantDefinitionsState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.snapshot().serialize(serializer)
    }
}

impl From<&Catalog> for state_v1::TenantDefinitionsStateSnapshot {
    fn from(catalog: &Catalog) -> Self {
        Self {
            entries: catalog
                .entries
                .iter()
                .map(|(id, definition)| state_v1::DefinitionEntry {
                    id: id.clone(),
                    definition: v1::Definition::from(definition).into(),
                })
                .collect(),
            revisions: catalog
                .revisions
                .iter()
                .map(|(id, revision)| state_v1::RevisionEntry {
                    id: id.clone(),
                    revision: *revision,
                })
                .collect(),
            removed_options: catalog
                .removed_options
                .iter()
                .map(|(id, options)| state_v1::RemovedOptionsEntry {
                    id: id.clone(),
                    option_ids: options.iter().cloned().collect(),
                })
                .collect(),
            starter_initialized: false,
        }
    }
}

impl TryFrom<state_v1::TenantDefinitionsStateSnapshot> for TenantDefinitionsState {
    type Error = IssueError;

    fn try_from(value: state_v1::TenantDefinitionsStateSnapshot) -> Result<Self, Self::Error> {
        Ok(Self {
            catalog: Catalog::try_from(&value)?,
            starter_initialized: value.starter_initialized,
        })
    }
}

impl From<TenantDefinitionsState> for state_v1::TenantDefinitionsStateSnapshot {
    fn from(value: TenantDefinitionsState) -> Self {
        value.snapshot()
    }
}

impl trogon_decider::StateSnapshot for TenantDefinitionsState {
    type Payload = Self;
}

impl AsRef<Self> for TenantDefinitionsState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotPayloadEncode for TenantDefinitionsState {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.snapshot().encode()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TenantSnapshotDecodeError {
    #[error(transparent)]
    Protobuf(#[from] trogonai_board_coordination_proto::tenants::TenantDefinitionsStateSnapshotPayloadError),
    #[error(transparent)]
    Catalog(#[from] IssueError),
}

impl SnapshotPayloadDecode for TenantDefinitionsState {
    type Error = TenantSnapshotDecodeError;

    fn decode(data: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Ok(Self::try_from(state_v1::TenantDefinitionsStateSnapshot::decode(data)?)?)
    }
}

impl SnapshotType for TenantDefinitionsState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        state_v1::TenantDefinitionsStateSnapshot::snapshot_type()
    }
}

impl Evolve<v1::TenantDefinitionsEvent> for TenantDefinitionsState {
    type Error = IssueError;

    fn evolve(self, event: &v1::TenantDefinitionsEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match &event.event {
            Some(TenantDefinitionsEventCase::DefinitionChanged(change)) => {
                state.catalog.apply(&DefinitionEvent::try_from(change.as_ref())?)?;
                Ok(state)
            }
            Some(TenantDefinitionsEventCase::StarterInitialized(_)) => {
                state.starter_initialized = true;
                Ok(state)
            }
            None => Err(IssueError::Invalid("tenant definition event")),
        }
    }
}

impl Terminal for TenantDefinitionsState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

#[derive(Clone, Debug)]
pub struct ChangeTenantDefinition {
    pub id: String,
    pub expected: u64,
    pub definition: Option<Definition>,
}

impl Decider for ChangeTenantDefinition {
    type StreamId = str;
    type State = TenantDefinitionsState;
    type Event = v1::TenantDefinitionsEvent;
    type DecideError = IssueError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        TENANT_DEFINITIONS_STREAM_ID
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let event = state
            .catalog
            .edit(&command.id, command.expected, command.definition.clone())?;
        Ok(Decision::event(v1::TenantDefinitionsEvent::from(&event)))
    }
}

#[derive(Clone, Debug)]
pub struct InitializeTenantDefinitions;

impl Decider for InitializeTenantDefinitions {
    type StreamId = str;
    type State = TenantDefinitionsState;
    type Event = v1::TenantDefinitionsEvent;
    type DecideError = IssueError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        TENANT_DEFINITIONS_STREAM_ID
    }

    fn decide(state: Active<Self::State>, _: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.starter_initialized() {
            return Err(IssueError::Invalid(STARTER_ALREADY_INITIALIZED));
        }
        let mut events: Vec<_> = state
            .catalog
            .starter_definitions()?
            .iter()
            .map(v1::TenantDefinitionsEvent::from)
            .collect();
        events.push(starter_initialized_event());
        trogon_decider::Events::from_vec(events)
            .map(Decision::events)
            .ok_or(IssueError::Invalid("tenant starter initialization event"))
    }
}

fn name(s: &str) -> bool {
    s == s.trim() && !s.is_empty() && s.len() <= 256
}
fn color(s: &str) -> bool {
    s.len() == 6 && s.bytes().all(|c| c.is_ascii_hexdigit())
}
impl Definition {
    fn validate_ids(&self, id: &str) -> Result<(), IssueError> {
        if self.id != id
            || !valid_definition_id(id)
            || self.options().iter().any(|option| !valid_option_id(&option.id))
            || matches!(&self.kind, DefinitionKind::Field { pinned_types, .. } if pinned_types.iter().any(|id| !valid_definition_id(id)))
        {
            return Err(IssueError::Invalid("tenant definition or option ID"));
        }
        Ok(())
    }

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
        if !valid_definition_id(id) {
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
                                !valid_option_id(&o.id)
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
        if !valid_definition_id(&event.id) {
            return Err(IssueError::Invalid("tenant definition ID"));
        }
        if let Some(value) = &event.definition {
            value.validate_ids(&event.id)?;
        }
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
            ) => valid_date(v),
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

impl From<&OptionDefinition> for v1::OptionDefinition {
    fn from(value: &OptionDefinition) -> Self {
        Self {
            id: value.id.clone(),
            name: value.name.clone(),
            description: value.description.clone(),
            color: value.color.clone(),
            retired: value.retired,
        }
    }
}

impl From<&v1::OptionDefinition> for OptionDefinition {
    fn from(value: &v1::OptionDefinition) -> Self {
        Self {
            id: value.id.clone(),
            name: value.name.clone(),
            description: value.description.clone(),
            color: value.color.clone(),
            retired: value.retired,
        }
    }
}

impl From<&FieldKind> for v1::FieldKind {
    fn from(value: &FieldKind) -> Self {
        let kind = match value {
            FieldKind::Text => FieldKindProto::Text(Box::new(v1::TextField {})),
            FieldKind::Number => FieldKindProto::Number(Box::new(v1::NumberField {})),
            FieldKind::Date => FieldKindProto::Date(Box::new(v1::DateField {})),
            FieldKind::SingleSelect(options) => FieldKindProto::SingleSelect(Box::new(v1::OptionsField {
                options: options.iter().map(v1::OptionDefinition::from).collect(),
            })),
            FieldKind::MultiSelect(options) => FieldKindProto::MultiSelect(Box::new(v1::OptionsField {
                options: options.iter().map(v1::OptionDefinition::from).collect(),
            })),
        };
        Self { kind: Some(kind) }
    }
}

impl TryFrom<&v1::FieldKind> for FieldKind {
    type Error = IssueError;

    fn try_from(value: &v1::FieldKind) -> Result<Self, Self::Error> {
        match &value.kind {
            Some(FieldKindProto::Text(_)) => Ok(Self::Text),
            Some(FieldKindProto::Number(_)) => Ok(Self::Number),
            Some(FieldKindProto::Date(_)) => Ok(Self::Date),
            Some(FieldKindProto::SingleSelect(options)) => Ok(Self::SingleSelect(
                options.options.iter().map(OptionDefinition::from).collect(),
            )),
            Some(FieldKindProto::MultiSelect(options)) => Ok(Self::MultiSelect(
                options.options.iter().map(OptionDefinition::from).collect(),
            )),
            None => Err(IssueError::Invalid("tenant field kind")),
        }
    }
}

impl From<&Definition> for v1::Definition {
    fn from(value: &Definition) -> Self {
        let kind = match &value.kind {
            DefinitionKind::IssueType { color } => {
                DefinitionKindProto::IssueType(Box::new(v1::IssueType { color: color.clone() }))
            }
            DefinitionKind::Field {
                kind,
                visibility,
                pinned_types,
                pin_untyped,
            } => DefinitionKindProto::Field(Box::new(v1::FieldDefinition {
                kind: v1::FieldKind::from(kind).into(),
                visibility: match visibility {
                    Visibility::Restricted => v1::Visibility::VISIBILITY_RESTRICTED.into(),
                    Visibility::Public => v1::Visibility::VISIBILITY_PUBLIC.into(),
                },
                pinned_type_ids: pinned_types.iter().cloned().collect(),
                pin_untyped: *pin_untyped,
            })),
        };
        Self {
            id: value.id.clone(),
            name: value.name.clone(),
            description: value.description.clone(),
            revision: value.revision,
            retired: value.retired,
            kind: Some(kind),
        }
    }
}

impl TryFrom<&v1::Definition> for Definition {
    type Error = IssueError;

    fn try_from(value: &v1::Definition) -> Result<Self, Self::Error> {
        let kind = match &value.kind {
            Some(DefinitionKindProto::IssueType(issue_type)) => DefinitionKind::IssueType {
                color: issue_type.color.clone(),
            },
            Some(DefinitionKindProto::Field(field)) => DefinitionKind::Field {
                kind: FieldKind::try_from(field.kind.as_option().ok_or(IssueError::Invalid("tenant field kind"))?)?,
                visibility: if field.visibility.to_i32() == v1::Visibility::VISIBILITY_PUBLIC as i32 {
                    Visibility::Public
                } else {
                    Visibility::Restricted
                },
                pinned_types: field.pinned_type_ids.iter().cloned().collect(),
                pin_untyped: field.pin_untyped,
            },
            None => return Err(IssueError::Invalid("tenant definition kind")),
        };
        Ok(Self {
            id: value.id.clone(),
            name: value.name.clone(),
            description: value.description.clone(),
            revision: value.revision,
            retired: value.retired,
            kind,
        })
    }
}

impl From<&DefinitionEvent> for v1::TenantDefinitionsEvent {
    fn from(value: &DefinitionEvent) -> Self {
        Self {
            event: Some(TenantDefinitionsEventCase::DefinitionChanged(Box::new(
                v1::DefinitionChanged {
                    id: value.id.clone(),
                    revision: value.revision,
                    definition: value
                        .definition
                        .as_ref()
                        .map_or_else(Default::default, |definition| v1::Definition::from(definition).into()),
                },
            ))),
        }
    }
}

impl TryFrom<&v1::DefinitionChanged> for DefinitionEvent {
    type Error = IssueError;

    fn try_from(value: &v1::DefinitionChanged) -> Result<Self, Self::Error> {
        Ok(Self {
            id: value.id.clone(),
            revision: value.revision,
            definition: value.definition.as_option().map(Definition::try_from).transpose()?,
        })
    }
}

fn starter_initialized_event() -> v1::TenantDefinitionsEvent {
    v1::TenantDefinitionsEvent {
        event: Some(TenantDefinitionsEventCase::StarterInitialized(Box::new(
            v1::StarterInitialized {},
        ))),
    }
}

impl TryFrom<&state_v1::TenantDefinitionsStateSnapshot> for Catalog {
    type Error = IssueError;

    fn try_from(value: &state_v1::TenantDefinitionsStateSnapshot) -> Result<Self, Self::Error> {
        let mut entries = BTreeMap::new();
        for entry in &value.entries {
            let definition = Definition::try_from(
                entry
                    .definition
                    .as_option()
                    .ok_or(IssueError::Invalid("tenant definition state entry"))?,
            )?;
            definition.validate_ids(&entry.id)?;
            if entries.insert(entry.id.clone(), definition).is_some() {
                return Err(IssueError::Invalid("duplicate tenant definition"));
            }
        }
        if value.revisions.iter().any(|entry| !valid_definition_id(&entry.id))
            || value
                .removed_options
                .iter()
                .any(|entry| !valid_definition_id(&entry.id) || entry.option_ids.iter().any(|id| !valid_option_id(id)))
        {
            return Err(IssueError::Invalid("tenant definition snapshot IDs"));
        }
        Ok(Self {
            entries,
            revisions: value
                .revisions
                .iter()
                .map(|entry| (entry.id.clone(), entry.revision))
                .collect(),
            removed_options: value
                .removed_options
                .iter()
                .map(|entry| {
                    (
                        entry.id.clone(),
                        entry.option_ids.iter().cloned().collect::<BTreeSet<_>>(),
                    )
                })
                .collect(),
        })
    }
}
