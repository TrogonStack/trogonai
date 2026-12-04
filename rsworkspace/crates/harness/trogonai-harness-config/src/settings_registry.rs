//! Settings admitted by the noninteractive configuration surface.

use serde_json::{Map, Value};

use crate::settings_parse::{SettingsLayer, SettingsReader};

mod constants;
pub use constants::SETTINGS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// A file layer described by the configuration surface.
pub enum ConfigScope {
    /// Preferences owned by the person running trogonai.
    Profile,
    /// Settings committed with a project.
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Value admission shared by settings mutation, overrides and completion.
pub enum SettingValueKind {
    /// A JSON boolean, with on/off CLI aliases.
    Boolean,
    /// A host-sized whole number with a lower bound.
    Unsigned {
        /// Least value accepted by the runtime owner.
        minimum: u64,
    },
    /// A name validated by the runtime theme owner.
    Theme,
    /// An existing release stream.
    Channel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// One preference offered through the restricted generic settings surface.
pub struct SettingDescriptor {
    /// Canonical dotted settings path.
    pub key: &'static str,
    /// Historical path retained for reading and targeted migration.
    pub legacy: Option<&'static str>,
    /// Whether the actual project parser admits this setting.
    pub project: bool,
    /// The runtime owner's accepted value shape.
    pub kind: SettingValueKind,
}

const fn boolean(key: &'static str, legacy: Option<&'static str>) -> SettingDescriptor {
    SettingDescriptor {
        key,
        legacy,
        project: false,
        kind: SettingValueKind::Boolean,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
/// Why a generic settings change was refused.
pub enum ConfigSettingError {
    #[error("unknown or dedicated setting; use config schema to list mutable settings")]
    /// The key has no generic control or belongs to a dedicated owner.
    Unknown,
    #[error("this setting is not allowed in a project file")]
    /// This operation cannot change a committed project file.
    ProjectForbidden,
    #[error("invalid setting value")]
    /// The value does not satisfy its runtime owner.
    InvalidValue,
    #[error("the setting container is not an object")]
    /// A container needed for the change is not an object.
    InvalidContainer,
}

impl SettingDescriptor {
    /// Finds a generic preference by its canonical or historical path.
    #[must_use]
    pub fn find(key: &str) -> Option<&'static Self> {
        SETTINGS
            .iter()
            .find(|descriptor| descriptor.key == key || descriptor.legacy == Some(key))
    }

    /// Checks whether the file layer admits this preference.
    ///
    /// # Errors
    /// Refuses profile-only preferences in project scope.
    pub fn check_scope(&self, scope: ConfigScope) -> Result<(), ConfigSettingError> {
        if scope == ConfigScope::Project && !self.project {
            return Err(ConfigSettingError::ProjectForbidden);
        }
        Ok(())
    }

    /// Reads a canonical child before falling back to its legacy child.
    #[must_use]
    pub fn read<'a>(&self, root: &'a Value) -> Option<&'a Value> {
        read_path(root, self.key).or_else(|| self.legacy.and_then(|key| read_path(root, key)))
    }

    /// Parses CLI text through the setting owner's value admission.
    ///
    /// # Errors
    /// Refuses malformed, out-of-range or unsupported values.
    pub fn parse_value(&self, raw: &str) -> Result<Value, ConfigSettingError> {
        let mut value = match self.kind {
            SettingValueKind::Boolean if raw == "on" => Value::Bool(true),
            SettingValueKind::Boolean if raw == "off" => Value::Bool(false),
            SettingValueKind::Theme | SettingValueKind::Channel => {
                if raw.starts_with('"') {
                    serde_json::from_str(raw).map_err(|_| ConfigSettingError::InvalidValue)?
                } else {
                    Value::String(raw.to_owned())
                }
            }
            _ => serde_json::from_str(raw).map_err(|_| ConfigSettingError::InvalidValue)?,
        };
        if self.kind == SettingValueKind::Channel {
            let channel = value
                .as_str()
                .and_then(trogonai_harness_types::Channel::parse)
                .ok_or(ConfigSettingError::InvalidValue)?;
            value = Value::String(channel.label().to_owned());
        }
        self.validate_value(&value)?;
        Ok(value)
    }

    fn validate_value(&self, value: &Value) -> Result<(), ConfigSettingError> {
        let valid = match self.kind {
            SettingValueKind::Boolean => value.is_boolean(),
            SettingValueKind::Unsigned { minimum } => value
                .as_u64()
                .is_some_and(|v| v >= minimum && usize::try_from(v).is_ok()),
            SettingValueKind::Theme => value
                .as_str()
                .is_some_and(|v| trogonai_harness_text::theme::validate_theme_name(v).is_ok()),
            SettingValueKind::Channel => value
                .as_str()
                .and_then(trogonai_harness_types::Channel::parse)
                .is_some(),
        };
        if !valid {
            return Err(ConfigSettingError::InvalidValue);
        }
        let mut root = Value::Object(Map::new());
        write_path(&mut root, self.key, Some(value.clone()))?;
        // The actual parser is the final authority on every admitted value.
        SettingsReader::new(SettingsLayer::Profile)
            .read(&root)
            .map_err(|_| ConfigSettingError::InvalidValue)?;
        Ok(())
    }

    /// Describes values admitted for this mutable preference.
    #[must_use]
    pub fn schema(&self) -> Value {
        match self.kind {
            SettingValueKind::Boolean => Schema::typed(SchemaType::One("boolean")).into_value(),
            SettingValueKind::Unsigned { minimum } => Schema {
                minimum: Some(minimum),
                maximum: Some(u64::try_from(usize::MAX).unwrap_or(u64::MAX)),
                ..Schema::typed(SchemaType::One("integer"))
            }
            .into_value(),
            SettingValueKind::Theme => Schema {
                min_length: Some(1),
                max_length: Some(64),
                pattern: Some("^[A-Za-z0-9_.-]+$"),
                not: Some(Box::new(Schema {
                    r#enum: Some(&[".", ".."]),
                    ..Schema::default()
                })),
                ..Schema::typed(SchemaType::One("string"))
            }
            .into_value(),
            SettingValueKind::Channel => Schema {
                r#enum: Some(&["stable", "dev"]),
                ..Schema::typed(SchemaType::One("string"))
            }
            .into_value(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// A settings change that cannot name a dedicated authority key.
pub struct ConfigSettingMutation {
    descriptor: &'static SettingDescriptor,
    scope: ConfigScope,
    value: Option<Value>,
}

impl ConfigSettingMutation {
    /// Admits one global preference assignment.
    ///
    /// # Errors
    /// Refuses unknown/dedicated keys, project writes and invalid values.
    pub fn set(key: &str, raw: &str, scope: ConfigScope) -> Result<Self, ConfigSettingError> {
        let descriptor = SettingDescriptor::find(key).ok_or(ConfigSettingError::Unknown)?;
        descriptor.check_scope(scope)?;
        if scope == ConfigScope::Project {
            return Err(ConfigSettingError::ProjectForbidden);
        }
        let value = descriptor.parse_value(raw)?;
        Ok(Self {
            descriptor,
            scope,
            value: Some(value),
        })
    }

    /// Admits removal of one global preference and its corresponding legacy leaf.
    ///
    /// # Errors
    /// Refuses unknown/dedicated keys and project writes.
    pub fn unset(key: &str, scope: ConfigScope) -> Result<Self, ConfigSettingError> {
        let descriptor = SettingDescriptor::find(key).ok_or(ConfigSettingError::Unknown)?;
        descriptor.check_scope(scope)?;
        if scope == ConfigScope::Project {
            return Err(ConfigSettingError::ProjectForbidden);
        }
        Ok(Self {
            descriptor,
            scope,
            value: None,
        })
    }

    /// The admitted canonical path.
    #[must_use]
    pub fn key(&self) -> &'static str {
        self.descriptor.key
    }
    /// The admitted file layer.
    #[must_use]
    pub fn scope(&self) -> ConfigScope {
        self.scope
    }
    /// The admitted value, or removal.
    #[must_use]
    pub fn value(&self) -> Option<&Value> {
        self.value.as_ref()
    }

    /// Applies the change atomically to a candidate document.
    ///
    /// # Errors
    /// Refuses invalid containers and leaves the caller document unchanged.
    pub fn apply(&self, root: &mut Value) -> Result<bool, ConfigSettingError> {
        let mut candidate = root.clone();
        write_path(&mut candidate, self.descriptor.key, self.value.clone())?;
        if let Some(legacy) = self.descriptor.legacy {
            write_path(&mut candidate, legacy, None)?;
        }
        let changed = *root != candidate;
        *root = candidate;
        Ok(changed)
    }
}

fn read_path<'a>(root: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(root, |value, segment| value.get(segment))
}

fn write_path(root: &mut Value, key: &'static str, value: Option<Value>) -> Result<(), ConfigSettingError> {
    let (container, leaf) = key.split_once('.').map_or((None, key), |(c, l)| (Some(c), l));
    let root = root.as_object_mut().ok_or(ConfigSettingError::InvalidContainer)?;
    let destination = match container {
        None => root,
        Some(name) => {
            if !root.contains_key(name) && value.is_none() {
                return Ok(());
            }
            root.entry(name)
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .ok_or(ConfigSettingError::InvalidContainer)?
        }
    };
    match value {
        Some(value) => {
            destination.insert(leaf.to_owned(), value);
        }
        None => {
            destination.remove(leaf);
        }
    }
    Ok(())
}

/// Schema for known file settings; readOnly marks dedicated control surfaces.
pub fn settings_schema(scope: ConfigScope) -> Value {
    let mut properties = Map::new();
    for descriptor in SETTINGS.iter().filter(|d| scope == ConfigScope::Profile || d.project) {
        let mut shape = descriptor.schema();
        shape["x-trogonai-mutable"] = Value::Bool(scope == ConfigScope::Profile);
        schema_property(&mut properties, descriptor.key, shape.clone());
        if let Some(alias) = descriptor.legacy {
            shape["deprecated"] = Value::Bool(true);
            shape["x-trogonai-canonical"] = Value::String(descriptor.key.to_owned());
            schema_property(&mut properties, alias, shape);
        }
    }
    for (key, shape, owner, project) in [
        (
            "provider_order",
            Schema {
                items: Some(Box::new(Schema::typed(SchemaType::One("string")))),
                ..Schema::typed(SchemaType::One("array"))
            }
            .into_value(),
            "--provider-order",
            true,
        ),
        ("provider_strict", Schema::boolean(), "--provider-strict", true),
        ("provider", Schema::string(), "provider", false),
        ("model", Schema::string(), "--model", false),
        ("codex_model", Schema::string(), "--provider and --model", false),
        ("grok_model", Schema::string(), "--provider and --model", false),
        (
            "models",
            Schema {
                additional_properties: Some(AdditionalProperties::Shape(Box::new(Schema::typed(SchemaType::One(
                    "string",
                ))))),
                ..Schema::typed(SchemaType::One("object"))
            }
            .into_value(),
            "--provider and --model",
            false,
        ),
        ("providers", Schema::object(), "provider configuration", false),
        (
            "review_model",
            Schema::string(),
            "permission reviewer configuration",
            false,
        ),
        (
            "permission_mode",
            Schema {
                r#enum: Some(&["ask", "auto", "full-access", "yolo"]),
                ..Schema::typed(SchemaType::One("string"))
            }
            .into_value(),
            "permissions",
            false,
        ),
        ("credential_source", Schema::string(), "login", false),
        ("yolo_acknowledged", Schema::boolean(), "permissions", false),
        (
            "first_call_tool_choice",
            Schema::string(),
            "typed tool configuration",
            false,
        ),
        ("fast_mode", Schema::boolean(), "--fast and --no-fast", false),
        (
            "ultrafast_mode",
            Schema::boolean(),
            "--ultrafast and --no-ultrafast",
            false,
        ),
        (
            "effort",
            Schema::typed(SchemaType::Many(&["string", "null"])).into_value(),
            "--effort",
            false,
        ),
        (
            "permission",
            Schema::typed(SchemaType::Many(&["string", "object"])).into_value(),
            "permissions and allowlist",
            false,
        ),
        (
            "skill_symlink_authorities",
            Schema::typed(SchemaType::One("array")).into_value(),
            "skill authority configuration",
            false,
        ),
        ("workspaces", Schema::object(), "workspace and MCP commands", false),
        ("context_limits", Schema::object(), "--context-limit", false),
    ] {
        if scope == ConfigScope::Project && !project {
            continue;
        }
        let mut shape = shape;
        shape["readOnly"] = Value::Bool(true);
        shape["x-trogonai-owner"] = Value::String(owner.to_owned());
        properties.insert(key.to_owned(), shape);
    }
    Schema {
        dialect: Some("https://json-schema.org/draft/2020-12/schema"),
        properties: Some(properties),
        additional_properties: Some(AdditionalProperties::Allowed(true)),
        ..Schema::typed(SchemaType::One("object"))
    }
    .into_value()
}

/// The JSON type a schema names: one name, or a list of them.
enum SchemaType {
    One(&'static str),
    Many(&'static [&'static str]),
}

impl SchemaType {
    fn into_value(self) -> Value {
        match self {
            Self::One(name) => Value::String(name.to_owned()),
            Self::Many(names) => names_value(names),
        }
    }
}

/// What a schema says about properties it does not list.
enum AdditionalProperties {
    Allowed(bool),
    Shape(Box<Schema>),
}

impl AdditionalProperties {
    fn into_value(self) -> Value {
        match self {
            Self::Allowed(allowed) => Value::Bool(allowed),
            Self::Shape(shape) => shape.into_value(),
        }
    }
}

fn names_value(names: &[&str]) -> Value {
    Value::Array(names.iter().map(|name| Value::String((*name).to_owned())).collect())
}

/// The slice of JSON Schema the configuration surface describes settings with.
///
/// The fields are declared in the order the keys are written, because the
/// document is shown to a person as it is serialized.
#[derive(Default)]
struct Schema {
    dialect: Option<&'static str>,
    kind: Option<SchemaType>,
    minimum: Option<u64>,
    maximum: Option<u64>,
    min_length: Option<u64>,
    max_length: Option<u64>,
    pattern: Option<&'static str>,
    not: Option<Box<Schema>>,
    r#enum: Option<&'static [&'static str]>,
    items: Option<Box<Schema>>,
    properties: Option<Map<String, Value>>,
    additional_properties: Option<AdditionalProperties>,
}

impl Schema {
    fn typed(kind: SchemaType) -> Self {
        Self {
            kind: Some(kind),
            ..Self::default()
        }
    }

    fn boolean() -> Value {
        Self::typed(SchemaType::One("boolean")).into_value()
    }

    fn string() -> Value {
        Self::typed(SchemaType::One("string")).into_value()
    }

    fn object() -> Value {
        Self::typed(SchemaType::One("object")).into_value()
    }

    /// The document, with its keys in the order the fields are declared and
    /// only the ones that are stated.
    fn into_value(self) -> Value {
        let mut document = Map::new();
        if let Some(dialect) = self.dialect {
            document.insert("$schema".to_owned(), Value::String(dialect.to_owned()));
        }
        if let Some(kind) = self.kind {
            document.insert("type".to_owned(), kind.into_value());
        }
        if let Some(minimum) = self.minimum {
            document.insert("minimum".to_owned(), Value::from(minimum));
        }
        if let Some(maximum) = self.maximum {
            document.insert("maximum".to_owned(), Value::from(maximum));
        }
        if let Some(min_length) = self.min_length {
            document.insert("minLength".to_owned(), Value::from(min_length));
        }
        if let Some(max_length) = self.max_length {
            document.insert("maxLength".to_owned(), Value::from(max_length));
        }
        if let Some(pattern) = self.pattern {
            document.insert("pattern".to_owned(), Value::String(pattern.to_owned()));
        }
        if let Some(not) = self.not {
            document.insert("not".to_owned(), not.into_value());
        }
        if let Some(names) = self.r#enum {
            document.insert("enum".to_owned(), names_value(names));
        }
        if let Some(items) = self.items {
            document.insert("items".to_owned(), items.into_value());
        }
        if let Some(properties) = self.properties {
            document.insert("properties".to_owned(), Value::Object(properties));
        }
        if let Some(additional) = self.additional_properties {
            document.insert("additionalProperties".to_owned(), additional.into_value());
        }
        Value::Object(document)
    }
}

fn schema_property(properties: &mut Map<String, Value>, key: &str, shape: Value) {
    if let Some((container, leaf)) = key.split_once('.') {
        let group = properties.entry(container).or_insert_with(|| {
            Schema {
                properties: Some(Map::new()),
                additional_properties: Some(AdditionalProperties::Allowed(true)),
                ..Schema::typed(SchemaType::One("object"))
            }
            .into_value()
        });
        group["properties"][leaf] = shape;
    } else {
        properties.insert(key.to_owned(), shape);
    }
}

/// Validated request-only settings, bounded by the mutable key registry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSettings {
    values: Vec<ConfigSettingMutation>,
}

impl RunSettings {
    /// Applies already validated later assignments without changing their authority.
    pub fn overlay(&mut self, later: &Self) {
        for mutation in &later.values {
            if let Some(existing) = self.values.iter_mut().find(|value| value.key() == mutation.key()) {
                *existing = mutation.clone();
            } else {
                self.values.push(mutation.clone());
            }
        }
    }

    /// Adds one KEY=VALUE assignment; repeated canonical keys replace earlier values.
    ///
    /// # Errors
    /// Refuses missing separators, unknown/dedicated keys and invalid values.
    pub fn push_assignment(&mut self, assignment: &str) -> Result<(), ConfigSettingError> {
        let (key, value) = assignment.split_once('=').ok_or(ConfigSettingError::InvalidValue)?;
        let mutation = ConfigSettingMutation::set(key, value, ConfigScope::Profile)?;
        if let Some(existing) = self.values.iter_mut().find(|value| value.key() == mutation.key()) {
            *existing = mutation;
        } else {
            self.values.push(mutation);
        }
        Ok(())
    }

    /// The actual settings parser's typed view of these admitted overrides.
    ///
    /// # Errors
    /// Refuses any value the runtime settings parser cannot admit.
    pub fn settings(&self) -> Result<crate::Settings, ConfigSettingError> {
        let mut root = Value::Object(Map::new());
        for mutation in &self.values {
            mutation.apply(&mut root)?;
        }
        crate::SettingsReader::new(crate::SettingsLayer::Profile)
            .read(&root)
            .map_err(|_| ConfigSettingError::InvalidValue)
    }

    /// Whether this launch states no additional settings.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}
