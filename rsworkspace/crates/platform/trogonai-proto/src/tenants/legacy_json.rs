use super::{TenantDefinitionsEventCase, v1};
use serde::Deserialize;
use std::collections::BTreeSet;
use v1::__buffa::oneof::definition::Kind as DefinitionKindProto;
use v1::__buffa::oneof::field_kind::Kind as FieldKindProto;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Visibility {
    Restricted,
    Public,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FieldKind {
    Text,
    Number,
    Date,
    SingleSelect(Vec<OptionDefinition>),
    MultiSelect(Vec<OptionDefinition>),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DefinitionKind {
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

#[derive(Deserialize)]
struct Definition {
    id: String,
    name: String,
    description: String,
    revision: u64,
    retired: bool,
    kind: DefinitionKind,
}

#[derive(Deserialize)]
struct DefinitionEvent {
    id: String,
    revision: u64,
    definition: Option<Definition>,
}

#[derive(Deserialize)]
struct OptionDefinition {
    id: String,
    name: String,
    description: String,
    color: String,
    retired: bool,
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

pub(super) fn decode(tag: &str, bytes: &[u8]) -> Result<Option<v1::TenantDefinitionsEvent>, serde_json::Error> {
    match tag {
        "tenant.issue_definition_changed" => {
            serde_json::from_slice::<DefinitionEvent>(bytes).map(|event| Some((&event).into()))
        }
        "tenant.issue_defaults_initialized" => serde_json::from_slice::<()>(bytes).map(|()| {
            Some(v1::TenantDefinitionsEvent {
                event: Some(TenantDefinitionsEventCase::StarterInitialized(Box::default())),
            })
        }),
        _ => Ok(None),
    }
}
