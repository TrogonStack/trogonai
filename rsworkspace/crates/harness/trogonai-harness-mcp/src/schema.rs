//! Deciding whether an instance matches a tool's JSON schema, locally.
//!
//! Everything the schema can ask for is bounded: document size, nesting depth,
//! node count, validation steps, reference hops, container sizes, number
//! lexemes and pattern work. The schema is somebody else's text, so none of it
//! is allowed to cost unbounded time.

use std::cmp::Ordering;
use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::number::{self, Number};
use crate::pattern;
use crate::schema_resolver::{self, Resolver, ResolverError};

pub use crate::schema_resolver::Dialect;

mod constants;
use constants::{DIALECT_2020_12, DIALECT_DRAFT_7};

/// The ceilings validation stays under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The largest schema document that will be read.
    pub max_schema_bytes: usize,
    /// The largest instance document that will be read.
    pub max_instance_bytes: usize,
    /// How deeply schemas and instances may nest.
    pub max_depth: usize,
    /// How many JSON nodes either document may hold.
    pub max_nodes: usize,
    /// How many validation steps one instance may take.
    pub max_steps: usize,
    /// How many `$ref` hops one validation may follow.
    pub max_ref_hops: usize,
    /// How many entries an array or object may hold.
    pub max_container_entries: usize,
    /// The longest number lexeme that will be read.
    pub max_number_bytes: usize,
    /// The largest exponent a number may name.
    pub max_number_exponent_abs: i64,
    /// How far a number may be expanded to decide divisibility.
    pub max_number_expanded_digits: usize,
    /// How many states a `pattern` may compile to.
    pub max_pattern_states: usize,
    /// The largest repeat count a `pattern` may name.
    pub max_pattern_repeat: usize,
    /// How many steps all `pattern` matching in one validation may take.
    pub max_pattern_steps: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_schema_bytes: 256 * 1024,
            max_instance_bytes: 1024 * 1024,
            max_depth: 64,
            max_nodes: 4096,
            max_steps: 100_000,
            max_ref_hops: 256,
            max_container_entries: 4096,
            max_number_bytes: 4096,
            max_number_exponent_abs: 1_000_000,
            max_number_expanded_digits: 8192,
            max_pattern_states: 2048,
            max_pattern_repeat: 1024,
            max_pattern_steps: 200_000,
        }
    }
}

/// Why validation could not reach an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    /// The schema is not a schema these rules can read.
    #[error("the document is not a JSON schema this validator can read")]
    InvalidSchema,
    /// The schema declares a `$schema` this validator does not implement.
    #[error("the schema declares a dialect this validator does not implement")]
    UnsupportedDialect,
    /// A reference names a document outside the schema, and nothing is fetched.
    #[error("the schema references a document it does not carry")]
    ExternalReference,
    /// A reference names a place inside the schema that is not there.
    #[error("the schema references a place it does not have")]
    UnresolvedReference,
    /// The schema is past one of the limits.
    #[error("the schema is past a validation limit")]
    SchemaLimitExceeded,
    /// The instance is past one of the limits.
    #[error("the instance is past a validation limit")]
    InstanceLimitExceeded,
    /// One of the two documents is not JSON.
    #[error("the document is not JSON")]
    InvalidJson,
}

impl From<ResolverError> for SchemaError {
    fn from(error: ResolverError) -> Self {
        match error {
            ResolverError::InvalidSchema => Self::InvalidSchema,
            ResolverError::LimitExceeded => Self::SchemaLimitExceeded,
            ResolverError::ExternalReference => Self::ExternalReference,
            ResolverError::UnresolvedReference => Self::UnresolvedReference,
        }
    }
}

/// Whether the local answer can be trusted for this schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assessment {
    /// Every keyword in the schema is one this validator decides itself.
    LocallyEvaluable,
    /// Something in the schema is outside the interoperable subset, so only
    /// the server's own answer counts.
    ServerAuthoritative,
}

/// Which keyword an instance failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    /// `type`
    Type,
    /// `const`
    Constant,
    /// `enum`
    Enumeration,
    /// `multipleOf`
    MultipleOf,
    /// `maximum`
    Maximum,
    /// `exclusiveMaximum`
    ExclusiveMaximum,
    /// `minimum`
    Minimum,
    /// `exclusiveMinimum`
    ExclusiveMinimum,
    /// `minLength`
    MinLength,
    /// `maxLength`
    MaxLength,
    /// `pattern`
    Pattern,
    /// `minItems`
    MinItems,
    /// `maxItems`
    MaxItems,
    /// `uniqueItems`
    UniqueItems,
    /// `additionalItems`
    AdditionalItems,
    /// `contains`
    Contains,
    /// `unevaluatedItems`
    UnevaluatedItems,
    /// `minProperties`
    MinProperties,
    /// `maxProperties`
    MaxProperties,
    /// `required`
    Required,
    /// `dependentRequired`
    DependentRequired,
    /// `properties`
    Properties,
    /// `patternProperties`
    PatternProperties,
    /// `additionalProperties`
    AdditionalProperties,
    /// `propertyNames`
    PropertyNames,
    /// `dependentSchemas`
    DependentSchemas,
    /// `dependencies`
    Dependencies,
    /// `unevaluatedProperties`
    UnevaluatedProperties,
    /// `allOf`
    AllOf,
    /// `anyOf`
    AnyOf,
    /// `oneOf`
    OneOf,
    /// `not`
    Not,
    /// `if`, `then` or `else`
    Conditional,
    /// `$ref` or `$dynamicRef`
    Reference,
}

impl Violation {
    /// The keyword's name as JSON Schema spells it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Type => "type",
            Self::Constant => "const",
            Self::Enumeration => "enum",
            Self::MultipleOf => "multipleOf",
            Self::Maximum => "maximum",
            Self::ExclusiveMaximum => "exclusiveMaximum",
            Self::Minimum => "minimum",
            Self::ExclusiveMinimum => "exclusiveMinimum",
            Self::MinLength => "minLength",
            Self::MaxLength => "maxLength",
            Self::Pattern => "pattern",
            Self::MinItems => "minItems",
            Self::MaxItems => "maxItems",
            Self::UniqueItems => "uniqueItems",
            Self::AdditionalItems => "additionalItems",
            Self::Contains => "contains",
            Self::UnevaluatedItems => "unevaluatedItems",
            Self::MinProperties => "minProperties",
            Self::MaxProperties => "maxProperties",
            Self::Required => "required",
            Self::DependentRequired => "dependentRequired",
            Self::Properties => "properties",
            Self::PatternProperties => "patternProperties",
            Self::AdditionalProperties => "additionalProperties",
            Self::PropertyNames => "propertyNames",
            Self::DependentSchemas => "dependentSchemas",
            Self::Dependencies => "dependencies",
            Self::UnevaluatedProperties => "unevaluatedProperties",
            Self::AllOf => "allOf",
            Self::AnyOf => "anyOf",
            Self::OneOf => "oneOf",
            Self::Not => "not",
            Self::Conditional => "if/then/else",
            Self::Reference => "$ref",
        }
    }
}

/// What validating an instance against a schema came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The instance matches.
    Valid,
    /// The instance fails this keyword.
    Invalid(Violation),
    /// The schema is outside the interoperable subset, so only the server can say.
    ServerAuthoritative,
}

fn detect_dialect(schema: &Value) -> Result<Dialect, SchemaError> {
    let Some(object) = schema.as_object() else {
        return Ok(Dialect::Draft202012);
    };
    let Some(declaration) = object.get("$schema") else {
        return Ok(Dialect::Draft202012);
    };
    let uri = string_value(declaration).ok_or(SchemaError::InvalidSchema)?;
    dialect_from_uri(uri)
}

fn dialect_from_uri(uri: &str) -> Result<Dialect, SchemaError> {
    if uri == DIALECT_2020_12 || uri.strip_suffix('#') == Some(DIALECT_2020_12) {
        return Ok(Dialect::Draft202012);
    }
    if uri == DIALECT_DRAFT_7 || uri.strip_suffix('#') == Some(DIALECT_DRAFT_7) {
        return Ok(Dialect::Draft7);
    }
    Err(SchemaError::UnsupportedDialect)
}

/// Reads a schema document and reports whether the runtime can decide calls against it.
///
/// # Errors
///
/// Returns [`SchemaError::InvalidJson`] when the text is not JSON, and
/// whatever [`validate_schema_value`] reports otherwise.
pub fn validate_schema_text(schema_json: &str, limits: &Limits) -> Result<Assessment, SchemaError> {
    if schema_json.len() > limits.max_schema_bytes {
        return Err(SchemaError::SchemaLimitExceeded);
    }
    let schema: Value = serde_json::from_str(schema_json).map_err(|_| SchemaError::InvalidJson)?;
    validate_schema_value(&schema, limits)
}

/// Reports whether the runtime can decide calls against a parsed schema.
///
/// # Errors
///
/// Returns [`SchemaError::InvalidSchema`] when the document breaks a rule of
/// its dialect, [`SchemaError::UnsupportedDialect`] when it declares a dialect
/// this validator does not implement, and [`SchemaError::SchemaLimitExceeded`]
/// when it is past `limits`.
pub fn validate_schema_value(schema: &Value, limits: &Limits) -> Result<Assessment, SchemaError> {
    let mut remaining = limits.max_nodes;
    check_json_bounds(schema, 0, &mut remaining, limits, BoundKind::Schema)?;
    let dialect = detect_dialect(schema)?;
    let resolver = Resolver::new(schema, dialect, resolver_limits(limits))?;
    validate_schema_with_resolver(schema, dialect, limits, &resolver)
}

fn validate_schema_with_resolver<'schema>(
    schema: &'schema Value,
    dialect: Dialect,
    limits: &Limits,
    resolver: &'schema Resolver<'schema>,
) -> Result<Assessment, SchemaError> {
    let mut context = SchemaContext {
        dialect,
        resolver,
        limits,
        nodes: 0,
        assessment: Assessment::LocallyEvaluable,
        reference_objects: HashSet::new(),
    };
    context.scan(schema, 0)?;
    context.nodes = 0;
    context.mark_reference_object(schema);
    context.check_references(schema, resolver.root_resource(), 0)?;
    Ok(context.assessment)
}

/// Validates an instance document against a schema document.
///
/// # Errors
///
/// Returns [`SchemaError::InvalidJson`] when either text is not JSON, and
/// whatever [`validate_value`] reports otherwise.
pub fn validate_text(schema_json: &str, instance_json: &str, limits: &Limits) -> Result<Outcome, SchemaError> {
    if schema_json.len() > limits.max_schema_bytes {
        return Err(SchemaError::SchemaLimitExceeded);
    }
    if instance_json.len() > limits.max_instance_bytes {
        return Err(SchemaError::InstanceLimitExceeded);
    }
    let schema: Value = serde_json::from_str(schema_json).map_err(|_| SchemaError::InvalidJson)?;
    let instance: Value = serde_json::from_str(instance_json).map_err(|_| SchemaError::InvalidJson)?;
    validate_value(&schema, &instance, limits)
}

/// Validates a parsed instance against a parsed schema.
///
/// # Errors
///
/// Returns [`SchemaError::InstanceLimitExceeded`] when the instance is past
/// `limits`, and whatever [`validate_schema_value`] reports about the schema.
pub fn validate_value(schema: &Value, instance: &Value, limits: &Limits) -> Result<Outcome, SchemaError> {
    let mut schema_remaining = limits.max_nodes;
    check_json_bounds(schema, 0, &mut schema_remaining, limits, BoundKind::Schema)?;
    let dialect = detect_dialect(schema)?;
    let resolver = Resolver::new(schema, dialect, resolver_limits(limits))?;
    let assessment = validate_schema_with_resolver(schema, dialect, limits, &resolver)?;
    let mut remaining = limits.max_nodes;
    check_json_bounds(instance, 0, &mut remaining, limits, BoundKind::Instance)?;
    if assessment == Assessment::ServerAuthoritative {
        return Ok(Outcome::ServerAuthoritative);
    }
    let mut context = ValidationContext {
        dialect,
        resolver: &resolver,
        limits,
        steps: 0,
        pattern_steps: 0,
        ref_hops: 0,
        dynamic_scope: Vec::new(),
    };
    let root = resolver.root_resource();
    Ok(match context.validate_at(schema, instance, 0, root)? {
        Some(violation) => Outcome::Invalid(violation),
        None => Outcome::Valid,
    })
}

fn resolver_limits(limits: &Limits) -> schema_resolver::Limits {
    schema_resolver::Limits {
        max_depth: limits.max_depth,
        max_nodes: limits.max_nodes,
        max_uri_bytes: limits.max_schema_bytes,
    }
}

/// Refuses a tool input schema that is not an object schema.
///
/// # Errors
///
/// Returns [`SchemaError::InvalidSchema`] when the schema does not say
/// `"type": "object"` at its root.
pub fn require_object_root(schema: &Value) -> Result<(), SchemaError> {
    let object = schema.as_object().ok_or(SchemaError::InvalidSchema)?;
    let type_value = object.get("type").ok_or(SchemaError::InvalidSchema)?;
    if type_value.as_str() != Some("object") {
        return Err(SchemaError::InvalidSchema);
    }
    Ok(())
}

struct SchemaContext<'schema> {
    dialect: Dialect,
    resolver: &'schema Resolver<'schema>,
    limits: &'schema Limits,
    nodes: usize,
    assessment: Assessment,
    reference_objects: HashSet<usize>,
}

impl<'schema> SchemaContext<'schema> {
    fn scan(&mut self, schema: &'schema Value, depth: usize) -> Result<(), SchemaError> {
        self.consume_node(depth)?;
        match schema {
            Value::Bool(_) => Ok(()),
            Value::Object(object) => {
                if object.len() > self.limits.max_container_entries {
                    return Err(SchemaError::SchemaLimitExceeded);
                }
                if self.dialect == Dialect::Draft7
                    && let Some(reference) = object.get("$ref")
                {
                    string_value(reference).ok_or(SchemaError::InvalidSchema)?;
                    return Ok(());
                }
                for (keyword, value) in object {
                    if !known_keyword(self.dialect, keyword) {
                        continue;
                    }
                    self.scan_keyword(keyword, value, depth)?;
                }
                Ok(())
            }
            _ => Err(SchemaError::InvalidSchema),
        }
    }

    fn scan_keyword(&mut self, keyword: &str, value: &'schema Value, depth: usize) -> Result<(), SchemaError> {
        let draft_2020 = self.dialect == Dialect::Draft202012;
        let draft_7 = self.dialect == Dialect::Draft7;
        if keyword == "$schema" {
            let dialect = string_value(value).ok_or(SchemaError::InvalidSchema)?;
            if dialect_from_uri(dialect)? != self.dialect {
                return Err(SchemaError::UnsupportedDialect);
            }
            return Ok(());
        }
        if matches!(
            keyword,
            "$id"
                | "$anchor"
                | "$ref"
                | "$comment"
                | "title"
                | "description"
                | "format"
                | "contentEncoding"
                | "contentMediaType"
        ) || (draft_2020 && matches!(keyword, "$dynamicAnchor" | "$dynamicRef"))
        {
            string_value(value).ok_or(SchemaError::InvalidSchema)?;
            return Ok(());
        }
        if keyword == "type" {
            return validate_type_keyword(value);
        }
        if keyword == "pattern" {
            let source = string_value(value).ok_or(SchemaError::InvalidSchema)?;
            self.assessment = combine_assessment(self.assessment, assess_pattern(source, self.limits)?);
            return Ok(());
        }
        if matches!(keyword, "enum" | "examples" | "required") {
            let array = value.as_array().ok_or(SchemaError::InvalidSchema)?;
            if array.len() > self.limits.max_container_entries {
                return Err(SchemaError::InvalidSchema);
            }
            if keyword == "required" {
                validate_unique_string_array(array)?;
            }
            return Ok(());
        }
        if matches!(
            keyword,
            "multipleOf" | "maximum" | "exclusiveMaximum" | "minimum" | "exclusiveMinimum"
        ) {
            let number = schema_number(value, self.limits)?;
            if keyword == "multipleOf" && (number.is_negative() || number.is_zero()) {
                return Err(SchemaError::InvalidSchema);
            }
            return Ok(());
        }
        if matches!(
            keyword,
            "maxLength" | "minLength" | "maxItems" | "minItems" | "maxProperties" | "minProperties"
        ) || (draft_2020 && matches!(keyword, "maxContains" | "minContains"))
        {
            non_negative_usize(value, self.limits)?;
            return Ok(());
        }
        if matches!(keyword, "uniqueItems" | "deprecated" | "readOnly" | "writeOnly") {
            if !value.is_boolean() {
                return Err(SchemaError::InvalidSchema);
            }
            return Ok(());
        }
        if draft_2020 && keyword == "$vocabulary" {
            let object = value.as_object().ok_or(SchemaError::InvalidSchema)?;
            for entry in object.values() {
                if !entry.is_boolean() {
                    return Err(SchemaError::InvalidSchema);
                }
            }
            return Ok(());
        }
        if keyword == "patternProperties" {
            let object = self.schema_map(value)?;
            for (source, child) in object {
                self.assessment = combine_assessment(self.assessment, assess_pattern(source, self.limits)?);
                self.scan(child, depth + 1)?;
            }
            return Ok(());
        }
        if keyword == "properties"
            || (draft_2020 && matches!(keyword, "$defs" | "dependentSchemas"))
            || (draft_7 && keyword == "definitions")
        {
            let object = self.schema_map(value)?;
            for child in object.values() {
                self.scan(child, depth + 1)?;
            }
            return Ok(());
        }
        if draft_2020 && keyword == "dependentRequired" {
            let object = self.schema_map(value)?;
            for names in object.values() {
                let names = names.as_array().ok_or(SchemaError::InvalidSchema)?;
                if names.len() > self.limits.max_container_entries {
                    return Err(SchemaError::InvalidSchema);
                }
                validate_unique_string_array(names)?;
            }
            return Ok(());
        }
        if draft_7 && keyword == "dependencies" {
            let object = self.schema_map(value)?;
            for dependency in object.values() {
                if let Some(names) = dependency.as_array() {
                    if names.len() > self.limits.max_container_entries {
                        return Err(SchemaError::InvalidSchema);
                    }
                    validate_unique_string_array(names)?;
                } else {
                    self.scan(dependency, depth + 1)?;
                }
            }
            return Ok(());
        }
        if matches!(keyword, "allOf" | "anyOf" | "oneOf") || (draft_2020 && keyword == "prefixItems") {
            let array = value.as_array().ok_or(SchemaError::InvalidSchema)?;
            if array.len() > self.limits.max_container_entries {
                return Err(SchemaError::InvalidSchema);
            }
            if keyword != "prefixItems" && array.is_empty() {
                return Err(SchemaError::InvalidSchema);
            }
            for child in array {
                self.scan(child, depth + 1)?;
            }
            return Ok(());
        }
        if draft_7
            && keyword == "items"
            && let Some(array) = value.as_array()
        {
            if array.len() > self.limits.max_container_entries {
                return Err(SchemaError::InvalidSchema);
            }
            for child in array {
                self.scan(child, depth + 1)?;
            }
            return Ok(());
        }
        if matches!(
            keyword,
            "items" | "contains" | "additionalProperties" | "propertyNames" | "if" | "then" | "else" | "not"
        ) || (draft_7 && keyword == "additionalItems")
            || (draft_2020 && matches!(keyword, "unevaluatedItems" | "unevaluatedProperties" | "contentSchema"))
        {
            return self.scan(value, depth + 1);
        }
        Ok(())
    }

    fn schema_map(&self, value: &'schema Value) -> Result<&'schema Map<String, Value>, SchemaError> {
        let object = value.as_object().ok_or(SchemaError::InvalidSchema)?;
        if object.len() > self.limits.max_container_entries {
            return Err(SchemaError::InvalidSchema);
        }
        Ok(object)
    }

    fn check_references(
        &mut self,
        schema: &'schema Value,
        inherited_resource: usize,
        depth: usize,
    ) -> Result<(), SchemaError> {
        self.consume_node(depth)?;
        let Some(object) = schema.as_object() else {
            return Ok(());
        };
        let resource = self.resolver.enter_resource(schema, inherited_resource)?;
        if let Some(value) = object.get("$ref") {
            let reference = string_value(value).ok_or(SchemaError::InvalidSchema)?;
            let target = self.resolver.resolve(resource, reference)?;
            self.check_reference_target(target.schema, target.resource_index, depth + 1)?;
            if self.dialect == Dialect::Draft7 {
                return Ok(());
            }
        }
        if let Some(value) = object.get("$dynamicRef") {
            let reference = string_value(value).ok_or(SchemaError::InvalidSchema)?;
            let target = self.resolver.resolve(resource, reference)?;
            self.check_reference_target(target.schema, target.resource_index, depth + 1)?;
        }
        for (keyword, value) in object {
            if !keyword_contains_schemas(self.dialect, keyword) {
                continue;
            }
            match value {
                Value::Object(children) => {
                    if schema_map_keyword(self.dialect, keyword) {
                        for child in children.values() {
                            if self.dialect == Dialect::Draft7 && keyword == "dependencies" && child.is_array() {
                                continue;
                            }
                            self.check_references(child, resource, depth + 1)?;
                        }
                    } else {
                        self.check_references(value, resource, depth + 1)?;
                    }
                }
                Value::Array(children) => {
                    for child in children {
                        self.check_references(child, resource, depth + 1)?;
                    }
                }
                Value::Bool(_) => self.check_references(value, resource, depth + 1)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn check_reference_target(
        &mut self,
        schema: &'schema Value,
        resource: usize,
        depth: usize,
    ) -> Result<(), SchemaError> {
        if self.mark_reference_object(schema) {
            return Ok(());
        }
        self.scan(schema, depth)?;
        self.check_references(schema, resource, depth)
    }

    fn mark_reference_object(&mut self, schema: &'schema Value) -> bool {
        let Some(object) = schema.as_object() else {
            return false;
        };
        if object.is_empty() {
            return false;
        }
        !self.reference_objects.insert(std::ptr::from_ref(schema).addr())
    }

    fn consume_node(&mut self, depth: usize) -> Result<(), SchemaError> {
        if depth > self.limits.max_depth {
            return Err(SchemaError::SchemaLimitExceeded);
        }
        self.nodes = self.nodes.checked_add(1).ok_or(SchemaError::SchemaLimitExceeded)?;
        if self.nodes > self.limits.max_nodes {
            return Err(SchemaError::SchemaLimitExceeded);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundKind {
    Schema,
    Instance,
}

impl BoundKind {
    const fn exceeded(self) -> SchemaError {
        match self {
            Self::Schema => SchemaError::SchemaLimitExceeded,
            Self::Instance => SchemaError::InstanceLimitExceeded,
        }
    }
}

fn check_json_bounds(
    value: &Value,
    depth: usize,
    remaining: &mut usize,
    limits: &Limits,
    kind: BoundKind,
) -> Result<(), SchemaError> {
    if depth > limits.max_depth || *remaining == 0 {
        return Err(kind.exceeded());
    }
    *remaining -= 1;
    match value {
        Value::Number(number) => {
            if number.to_string().len() > limits.max_number_bytes {
                return Err(kind.exceeded());
            }
        }
        Value::Array(array) => {
            if array.len() > limits.max_container_entries {
                return Err(kind.exceeded());
            }
            for child in array {
                check_json_bounds(child, depth + 1, remaining, limits, kind)?;
            }
        }
        Value::Object(object) => {
            if object.len() > limits.max_container_entries {
                return Err(kind.exceeded());
            }
            for child in object.values() {
                check_json_bounds(child, depth + 1, remaining, limits, kind)?;
            }
        }
        _ => {}
    }
    Ok(())
}

struct Evaluation {
    item_count: usize,
    property_count: usize,
    items: Vec<bool>,
    properties: Vec<bool>,
}

impl Evaluation {
    fn init(instance: &Value) -> Self {
        Self {
            item_count: instance.as_array().map_or(0, Vec::len),
            property_count: instance.as_object().map_or(0, Map::len),
            items: Vec::new(),
            properties: Vec::new(),
        }
    }

    fn mark_item(&mut self, index: usize) {
        if self.items.is_empty() && self.item_count != 0 {
            self.items = vec![false; self.item_count];
        }
        self.items[index] = true;
    }

    fn mark_property(&mut self, index: usize) {
        if self.properties.is_empty() && self.property_count != 0 {
            self.properties = vec![false; self.property_count];
        }
        self.properties[index] = true;
    }

    fn item_is_marked(&self, index: usize) -> bool {
        self.items.get(index).copied().unwrap_or(false)
    }

    fn property_is_marked(&self, index: usize) -> bool {
        self.properties.get(index).copied().unwrap_or(false)
    }

    fn merge(&mut self, other: &Self) {
        if !other.items.is_empty() {
            if self.items.is_empty() {
                self.items = vec![false; self.item_count];
            }
            for (target, source) in self.items.iter_mut().zip(&other.items) {
                *target |= *source;
            }
        }
        if !other.properties.is_empty() {
            if self.properties.is_empty() {
                self.properties = vec![false; self.property_count];
            }
            for (target, source) in self.properties.iter_mut().zip(&other.properties) {
                *target |= *source;
            }
        }
    }
}

struct ValidationContext<'schema> {
    dialect: Dialect,
    resolver: &'schema Resolver<'schema>,
    limits: &'schema Limits,
    steps: usize,
    pattern_steps: usize,
    ref_hops: usize,
    dynamic_scope: Vec<usize>,
}

impl<'schema> ValidationContext<'schema> {
    fn inherited_resource(&self) -> usize {
        self.dynamic_scope
            .last()
            .copied()
            .unwrap_or_else(|| self.resolver.root_resource())
    }

    fn validate(
        &mut self,
        schema: &'schema Value,
        instance: &Value,
        depth: usize,
    ) -> Result<Option<Violation>, SchemaError> {
        let inherited = self.inherited_resource();
        self.validate_at(schema, instance, depth, inherited)
    }

    fn validate_collect(
        &mut self,
        schema: &'schema Value,
        instance: &Value,
        depth: usize,
        evaluated: &mut Evaluation,
    ) -> Result<Option<Violation>, SchemaError> {
        let inherited = self.inherited_resource();
        self.validate_collect_at(schema, instance, depth, inherited, evaluated)
    }

    fn validate_collect_at(
        &mut self,
        schema: &'schema Value,
        instance: &Value,
        depth: usize,
        inherited_resource: usize,
        evaluated: &mut Evaluation,
    ) -> Result<Option<Violation>, SchemaError> {
        let mut nested = Evaluation::init(instance);
        let violation = self.validate_at_collect(schema, instance, depth, inherited_resource, &mut nested)?;
        if violation.is_none() {
            evaluated.merge(&nested);
        }
        Ok(violation)
    }

    fn validate_at(
        &mut self,
        schema: &'schema Value,
        instance: &Value,
        depth: usize,
        inherited_resource: usize,
    ) -> Result<Option<Violation>, SchemaError> {
        let mut evaluated = Evaluation::init(instance);
        self.validate_at_collect(schema, instance, depth, inherited_resource, &mut evaluated)
    }

    fn validate_at_collect(
        &mut self,
        schema: &'schema Value,
        instance: &Value,
        depth: usize,
        inherited_resource: usize,
        evaluated: &mut Evaluation,
    ) -> Result<Option<Violation>, SchemaError> {
        self.consume_step(depth)?;
        if let Value::Bool(allowed) = schema {
            return Ok(if *allowed { None } else { Some(Violation::Not) });
        }
        let object = schema.as_object().ok_or(SchemaError::InvalidSchema)?;
        let resource = self.resolver.enter_resource(schema, inherited_resource)?;
        let pushed_resource = self.dynamic_scope.last() != Some(&resource);
        if pushed_resource {
            self.dynamic_scope.push(resource);
        }
        let outcome = self.validate_keywords(object, instance, depth, resource, evaluated);
        if pushed_resource {
            self.dynamic_scope.pop();
        }
        outcome
    }

    fn validate_keywords(
        &mut self,
        object: &'schema Map<String, Value>,
        instance: &Value,
        depth: usize,
        resource: usize,
        evaluated: &mut Evaluation,
    ) -> Result<Option<Violation>, SchemaError> {
        if let Some(reference) = object.get("$ref") {
            let reference = reference.as_str().ok_or(SchemaError::InvalidSchema)?;
            self.consume_reference()?;
            let outcome = self.follow_reference(resource, reference, instance, depth, evaluated);
            self.ref_hops -= 1;
            if outcome?.is_some() {
                return Ok(Some(Violation::Reference));
            }
            if self.dialect == Dialect::Draft7 {
                return Ok(None);
            }
        }
        if let Some(reference) = object.get("$dynamicRef") {
            let reference = reference.as_str().ok_or(SchemaError::InvalidSchema)?;
            self.consume_reference()?;
            let outcome = self.follow_dynamic_reference(resource, reference, instance, depth, evaluated);
            self.ref_hops -= 1;
            if outcome?.is_some() {
                return Ok(Some(Violation::Reference));
            }
        }

        if let Some(types) = object.get("type")
            && !matches_type(instance, types, self.limits)?
        {
            return Ok(Some(Violation::Type));
        }
        if let Some(constant) = object.get("const") {
            self.consume_step(depth + 1)?;
            if !json_equal(instance, constant, self.limits)? {
                return Ok(Some(Violation::Constant));
            }
        }
        if let Some(enumeration) = object.get("enum") {
            let candidates = enumeration.as_array().ok_or(SchemaError::InvalidSchema)?;
            let mut matched = false;
            for candidate in candidates {
                self.consume_step(depth + 1)?;
                if json_equal(instance, candidate, self.limits)? {
                    matched = true;
                    break;
                }
            }
            if !matched {
                return Ok(Some(Violation::Enumeration));
            }
        }

        if let Some(number) = instance_number(instance, self.limits)? {
            if let Some(value) = object.get("multipleOf") {
                let divisor = schema_number(value, self.limits)?;
                let divides =
                    number
                        .is_multiple_of(&divisor, &number_limits(self.limits))
                        .map_err(|error| match error {
                            number::NumberError::LimitExceeded => SchemaError::InstanceLimitExceeded,
                            number::NumberError::Invalid => SchemaError::InvalidSchema,
                        })?;
                if !divides {
                    return Ok(Some(Violation::MultipleOf));
                }
            }
            if let Some(value) = object.get("maximum")
                && number.cmp(&schema_number(value, self.limits)?) == Ordering::Greater
            {
                return Ok(Some(Violation::Maximum));
            }
            if let Some(value) = object.get("exclusiveMaximum")
                && number.cmp(&schema_number(value, self.limits)?) != Ordering::Less
            {
                return Ok(Some(Violation::ExclusiveMaximum));
            }
            if let Some(value) = object.get("minimum")
                && number.cmp(&schema_number(value, self.limits)?) == Ordering::Less
            {
                return Ok(Some(Violation::Minimum));
            }
            if let Some(value) = object.get("exclusiveMinimum")
                && number.cmp(&schema_number(value, self.limits)?) != Ordering::Greater
            {
                return Ok(Some(Violation::ExclusiveMinimum));
            }
        }

        if let Some(text) = instance.as_str() {
            let length = text.chars().count();
            if let Some(value) = object.get("minLength")
                && length < non_negative_usize(value, self.limits)?
            {
                return Ok(Some(Violation::MinLength));
            }
            if let Some(value) = object.get("maxLength")
                && length > non_negative_usize(value, self.limits)?
            {
                return Ok(Some(Violation::MaxLength));
            }
            if let Some(value) = object.get("pattern") {
                let source = value.as_str().ok_or(SchemaError::InvalidSchema)?;
                if !self.matches_pattern(source, text)? {
                    return Ok(Some(Violation::Pattern));
                }
            }
        }
        if let Some(items) = instance.as_array()
            && let Some(violation) = self.validate_array(object, items, depth, evaluated)?
        {
            return Ok(Some(violation));
        }
        if let Some(properties) = instance.as_object()
            && let Some(violation) = self.validate_object(object, instance, properties, depth, evaluated)?
        {
            return Ok(Some(violation));
        }

        if let Some(all_of) = object.get("allOf") {
            for child in all_of.as_array().ok_or(SchemaError::InvalidSchema)? {
                if self.validate_collect(child, instance, depth + 1, evaluated)?.is_some() {
                    return Ok(Some(Violation::AllOf));
                }
            }
        }
        if let Some(any_of) = object.get("anyOf") {
            let mut matched = false;
            for child in any_of.as_array().ok_or(SchemaError::InvalidSchema)? {
                if self.validate_collect(child, instance, depth + 1, evaluated)?.is_none() {
                    matched = true;
                }
            }
            if !matched {
                return Ok(Some(Violation::AnyOf));
            }
        }
        if let Some(one_of) = object.get("oneOf") {
            let mut matches = 0usize;
            for child in one_of.as_array().ok_or(SchemaError::InvalidSchema)? {
                if self.validate_collect(child, instance, depth + 1, evaluated)?.is_none() {
                    matches = matches.checked_add(1).ok_or(SchemaError::InstanceLimitExceeded)?;
                }
            }
            if matches != 1 {
                return Ok(Some(Violation::OneOf));
            }
        }
        if let Some(not_schema) = object.get("not")
            && self.validate(not_schema, instance, depth + 1)?.is_none()
        {
            return Ok(Some(Violation::Not));
        }
        if let Some(if_schema) = object.get("if") {
            let condition_matches = self
                .validate_collect(if_schema, instance, depth + 1, evaluated)?
                .is_none();
            let selected = if condition_matches {
                object.get("then")
            } else {
                object.get("else")
            };
            if let Some(branch) = selected
                && self.validate_collect(branch, instance, depth + 1, evaluated)?.is_some()
            {
                return Ok(Some(Violation::Conditional));
            }
        }
        if self.dialect == Dialect::Draft202012
            && let Some(items) = instance.as_array()
            && let Some(unevaluated) = object.get("unevaluatedItems")
        {
            for (index, item) in items.iter().enumerate() {
                if evaluated.item_is_marked(index) {
                    continue;
                }
                if self.validate(unevaluated, item, depth + 1)?.is_some() {
                    return Ok(Some(Violation::UnevaluatedItems));
                }
                evaluated.mark_item(index);
            }
        }
        if self.dialect == Dialect::Draft202012
            && let Some(properties) = instance.as_object()
            && let Some(unevaluated) = object.get("unevaluatedProperties")
        {
            for (index, value) in properties.values().enumerate() {
                if evaluated.property_is_marked(index) {
                    continue;
                }
                if self.validate(unevaluated, value, depth + 1)?.is_some() {
                    return Ok(Some(Violation::UnevaluatedProperties));
                }
                evaluated.mark_property(index);
            }
        }
        Ok(None)
    }

    fn follow_reference(
        &mut self,
        resource: usize,
        reference: &str,
        instance: &Value,
        depth: usize,
        evaluated: &mut Evaluation,
    ) -> Result<Option<Violation>, SchemaError> {
        let target = self.resolver.resolve(resource, reference)?;
        self.validate_collect_at(target.schema, instance, depth + 1, target.resource_index, evaluated)
    }

    fn follow_dynamic_reference(
        &mut self,
        resource: usize,
        reference: &str,
        instance: &Value,
        depth: usize,
        evaluated: &mut Evaluation,
    ) -> Result<Option<Violation>, SchemaError> {
        let static_target = self.resolver.resolve(resource, reference)?;
        let mut target_schema = static_target.schema;
        let mut target_resource = static_target.resource_index;
        if static_target.anchor_kind == Some(schema_resolver::AnchorKind::Dynamic) {
            let name = static_target.anchor_name.ok_or(SchemaError::InvalidSchema)?;
            for &scope_resource in &self.dynamic_scope {
                if let Some(dynamic_target) = self.resolver.dynamic_anchor(scope_resource, name) {
                    target_schema = dynamic_target;
                    target_resource = scope_resource;
                    break;
                }
            }
        }
        self.validate_collect_at(target_schema, instance, depth + 1, target_resource, evaluated)
    }

    fn validate_array(
        &mut self,
        schema: &'schema Map<String, Value>,
        instance: &[Value],
        depth: usize,
        evaluated: &mut Evaluation,
    ) -> Result<Option<Violation>, SchemaError> {
        if instance.len() > self.limits.max_container_entries {
            return Err(SchemaError::InstanceLimitExceeded);
        }
        if let Some(value) = schema.get("minItems")
            && instance.len() < non_negative_usize(value, self.limits)?
        {
            return Ok(Some(Violation::MinItems));
        }
        if let Some(value) = schema.get("maxItems")
            && instance.len() > non_negative_usize(value, self.limits)?
        {
            return Ok(Some(Violation::MaxItems));
        }
        if let Some(value) = schema.get("uniqueItems")
            && value.as_bool().ok_or(SchemaError::InvalidSchema)?
        {
            for (left_index, left) in instance.iter().enumerate() {
                for right in &instance[left_index + 1..] {
                    self.consume_step(depth + 1)?;
                    if json_equal(left, right, self.limits)? {
                        return Ok(Some(Violation::UniqueItems));
                    }
                }
            }
        }

        if self.dialect == Dialect::Draft7 {
            if let Some(items) = schema.get("items") {
                if let Some(tuple) = items.as_array() {
                    let tuple_count = tuple.len().min(instance.len());
                    for (child, item) in tuple.iter().zip(instance).take(tuple_count) {
                        if self.validate(child, item, depth + 1)?.is_some() {
                            return Ok(Some(Violation::Type));
                        }
                    }
                    for index in 0..tuple_count {
                        evaluated.mark_item(index);
                    }
                    if let Some(additional) = schema.get("additionalItems") {
                        for (index, item) in instance.iter().enumerate().skip(tuple_count) {
                            if self.validate(additional, item, depth + 1)?.is_some() {
                                return Ok(Some(Violation::AdditionalItems));
                            }
                            evaluated.mark_item(index);
                        }
                    }
                } else {
                    for (index, item) in instance.iter().enumerate() {
                        if self.validate(items, item, depth + 1)?.is_some() {
                            return Ok(Some(Violation::Type));
                        }
                        evaluated.mark_item(index);
                    }
                }
            }
        } else {
            let mut prefix_count = 0usize;
            if let Some(prefix) = schema.get("prefixItems") {
                let prefix = prefix.as_array().ok_or(SchemaError::InvalidSchema)?;
                prefix_count = prefix.len().min(instance.len());
                for (child, item) in prefix.iter().zip(instance).take(prefix_count) {
                    if self.validate(child, item, depth + 1)?.is_some() {
                        return Ok(Some(Violation::Type));
                    }
                }
                for index in 0..prefix_count {
                    evaluated.mark_item(index);
                }
            }
            if let Some(items_schema) = schema.get("items") {
                for (index, item) in instance.iter().enumerate().skip(prefix_count) {
                    if self.validate(items_schema, item, depth + 1)?.is_some() {
                        return Ok(Some(Violation::Type));
                    }
                    evaluated.mark_item(index);
                }
            }
        }
        if let Some(contains_schema) = schema.get("contains") {
            let mut matches = 0usize;
            for (index, item) in instance.iter().enumerate() {
                if self.validate(contains_schema, item, depth + 1)?.is_none() {
                    matches = matches.checked_add(1).ok_or(SchemaError::InstanceLimitExceeded)?;
                    evaluated.mark_item(index);
                }
            }
            let draft_2020 = self.dialect == Dialect::Draft202012;
            let minimum = match schema.get("minContains").filter(|_| draft_2020) {
                Some(value) => non_negative_usize(value, self.limits)?,
                None => 1,
            };
            let maximum = match schema.get("maxContains").filter(|_| draft_2020) {
                Some(value) => non_negative_usize(value, self.limits)?,
                None => usize::MAX,
            };
            if matches < minimum || matches > maximum {
                return Ok(Some(Violation::Contains));
            }
        }
        Ok(None)
    }

    fn validate_object(
        &mut self,
        schema: &'schema Map<String, Value>,
        instance: &Value,
        properties: &Map<String, Value>,
        depth: usize,
        evaluated: &mut Evaluation,
    ) -> Result<Option<Violation>, SchemaError> {
        if properties.len() > self.limits.max_container_entries {
            return Err(SchemaError::InstanceLimitExceeded);
        }
        if let Some(value) = schema.get("minProperties")
            && properties.len() < non_negative_usize(value, self.limits)?
        {
            return Ok(Some(Violation::MinProperties));
        }
        if let Some(value) = schema.get("maxProperties")
            && properties.len() > non_negative_usize(value, self.limits)?
        {
            return Ok(Some(Violation::MaxProperties));
        }
        if let Some(required) = schema.get("required") {
            for name in required.as_array().ok_or(SchemaError::InvalidSchema)? {
                let name = name.as_str().ok_or(SchemaError::InvalidSchema)?;
                if !properties.contains_key(name) {
                    return Ok(Some(Violation::Required));
                }
            }
        }

        let property_schemas = schema.get("properties");
        let pattern_properties = schema.get("patternProperties");
        let mut covered = vec![false; properties.len()];
        for (property_index, (name, value)) in properties.iter().enumerate() {
            if let Some(schemas) = property_schemas
                && let Some(property_schema) = schemas.as_object().ok_or(SchemaError::InvalidSchema)?.get(name)
            {
                if self.validate(property_schema, value, depth + 1)?.is_some() {
                    return Ok(Some(Violation::Properties));
                }
                covered[property_index] = true;
                evaluated.mark_property(property_index);
            }
            if let Some(patterns) = pattern_properties {
                let patterns = patterns.as_object().ok_or(SchemaError::InvalidSchema)?;
                for (source, pattern_schema) in patterns {
                    if !self.matches_pattern(source, name)? {
                        continue;
                    }
                    if self.validate(pattern_schema, value, depth + 1)?.is_some() {
                        return Ok(Some(Violation::PatternProperties));
                    }
                    covered[property_index] = true;
                    evaluated.mark_property(property_index);
                }
            }
        }
        if let Some(additional) = schema.get("additionalProperties") {
            for (property_index, value) in properties.values().enumerate() {
                if covered[property_index] {
                    continue;
                }
                if self.validate(additional, value, depth + 1)?.is_some() {
                    return Ok(Some(Violation::AdditionalProperties));
                }
                evaluated.mark_property(property_index);
            }
        }
        if let Some(property_names) = schema.get("propertyNames") {
            for name in properties.keys() {
                let name = Value::String(name.clone());
                if self.validate(property_names, &name, depth + 1)?.is_some() {
                    return Ok(Some(Violation::PropertyNames));
                }
            }
        }
        if let Some(dependencies) = schema.get("dependentRequired") {
            let dependencies = dependencies.as_object().ok_or(SchemaError::InvalidSchema)?;
            for (trigger, names) in dependencies {
                if !properties.contains_key(trigger) {
                    continue;
                }
                for name in names.as_array().ok_or(SchemaError::InvalidSchema)? {
                    let name = name.as_str().ok_or(SchemaError::InvalidSchema)?;
                    if !properties.contains_key(name) {
                        return Ok(Some(Violation::DependentRequired));
                    }
                }
            }
        }
        if let Some(dependencies) = schema.get("dependentSchemas") {
            let dependencies = dependencies.as_object().ok_or(SchemaError::InvalidSchema)?;
            for (trigger, dependency) in dependencies {
                if !properties.contains_key(trigger) {
                    continue;
                }
                if self
                    .validate_collect(dependency, instance, depth + 1, evaluated)?
                    .is_some()
                {
                    return Ok(Some(Violation::DependentSchemas));
                }
            }
        }
        if self.dialect == Dialect::Draft7
            && let Some(dependencies) = schema.get("dependencies")
        {
            let dependencies = dependencies.as_object().ok_or(SchemaError::InvalidSchema)?;
            for (trigger, dependency) in dependencies {
                if !properties.contains_key(trigger) {
                    continue;
                }
                if let Some(names) = dependency.as_array() {
                    for name in names {
                        let name = name.as_str().ok_or(SchemaError::InvalidSchema)?;
                        if !properties.contains_key(name) {
                            return Ok(Some(Violation::Dependencies));
                        }
                    }
                } else if self
                    .validate_collect(dependency, instance, depth + 1, evaluated)?
                    .is_some()
                {
                    return Ok(Some(Violation::Dependencies));
                }
            }
        }
        Ok(None)
    }

    fn consume_step(&mut self, depth: usize) -> Result<(), SchemaError> {
        if depth > self.limits.max_depth {
            return Err(SchemaError::InstanceLimitExceeded);
        }
        self.steps = self.steps.checked_add(1).ok_or(SchemaError::InstanceLimitExceeded)?;
        if self.steps > self.limits.max_steps {
            return Err(SchemaError::InstanceLimitExceeded);
        }
        Ok(())
    }

    fn consume_reference(&mut self) -> Result<(), SchemaError> {
        self.ref_hops = self.ref_hops.checked_add(1).ok_or(SchemaError::InstanceLimitExceeded)?;
        if self.ref_hops > self.limits.max_ref_hops {
            return Err(SchemaError::InstanceLimitExceeded);
        }
        Ok(())
    }

    fn matches_pattern(&mut self, source: &str, text: &str) -> Result<bool, SchemaError> {
        pattern::matches(source, text, &pattern_limits(self.limits), &mut self.pattern_steps).map_err(|error| {
            match error {
                pattern::PatternError::Invalid => SchemaError::InvalidSchema,
                pattern::PatternError::LimitExceeded => SchemaError::InstanceLimitExceeded,
            }
        })
    }
}

fn validate_type_keyword(value: &Value) -> Result<(), SchemaError> {
    if let Some(name) = value.as_str() {
        if !valid_type_name(name) {
            return Err(SchemaError::InvalidSchema);
        }
        return Ok(());
    }
    let names = value.as_array().ok_or(SchemaError::InvalidSchema)?;
    if names.is_empty() {
        return Err(SchemaError::InvalidSchema);
    }
    for (index, item) in names.iter().enumerate() {
        let name = string_value(item).ok_or(SchemaError::InvalidSchema)?;
        if !valid_type_name(name) {
            return Err(SchemaError::InvalidSchema);
        }
        if names[..index].iter().any(|previous| previous.as_str() == Some(name)) {
            return Err(SchemaError::InvalidSchema);
        }
    }
    Ok(())
}

fn validate_unique_string_array(items: &[Value]) -> Result<(), SchemaError> {
    for (index, item) in items.iter().enumerate() {
        let name = string_value(item).ok_or(SchemaError::InvalidSchema)?;
        if items[..index].iter().any(|previous| previous.as_str() == Some(name)) {
            return Err(SchemaError::InvalidSchema);
        }
    }
    Ok(())
}

fn number_limits(limits: &Limits) -> number::Limits {
    number::Limits {
        max_lexeme_bytes: limits.max_number_bytes,
        max_exponent_abs: limits.max_number_exponent_abs,
        max_expanded_digits: limits.max_number_expanded_digits,
    }
}

fn pattern_limits(limits: &Limits) -> pattern::Limits {
    pattern::Limits {
        max_depth: limits.max_depth,
        max_states: limits.max_pattern_states,
        max_repeat: limits.max_pattern_repeat,
        max_steps: limits.max_pattern_steps,
    }
}

fn assess_pattern(source: &str, limits: &Limits) -> Result<Assessment, SchemaError> {
    match pattern::validate(source, &pattern_limits(limits)) {
        Ok(()) => Ok(Assessment::LocallyEvaluable),
        Err(pattern::PatternError::Invalid) => Ok(Assessment::ServerAuthoritative),
        Err(pattern::PatternError::LimitExceeded) => Err(SchemaError::SchemaLimitExceeded),
    }
}

const fn combine_assessment(left: Assessment, right: Assessment) -> Assessment {
    if matches!(left, Assessment::ServerAuthoritative) || matches!(right, Assessment::ServerAuthoritative) {
        Assessment::ServerAuthoritative
    } else {
        Assessment::LocallyEvaluable
    }
}

fn schema_number(value: &Value, limits: &Limits) -> Result<Number, SchemaError> {
    number::from_value(value, &number_limits(limits))
        .map_err(|error| match error {
            number::NumberError::LimitExceeded => SchemaError::SchemaLimitExceeded,
            number::NumberError::Invalid => SchemaError::InvalidSchema,
        })?
        .ok_or(SchemaError::InvalidSchema)
}

fn instance_number(value: &Value, limits: &Limits) -> Result<Option<Number>, SchemaError> {
    number::from_value(value, &number_limits(limits)).map_err(|error| match error {
        number::NumberError::LimitExceeded => SchemaError::InstanceLimitExceeded,
        number::NumberError::Invalid => SchemaError::InvalidJson,
    })
}

fn non_negative_usize(value: &Value, limits: &Limits) -> Result<usize, SchemaError> {
    schema_number(value, limits)?
        .to_non_negative_usize()
        .ok_or(SchemaError::InvalidSchema)
}

fn matches_type(instance: &Value, type_value: &Value, limits: &Limits) -> Result<bool, SchemaError> {
    if let Some(name) = type_value.as_str() {
        return matches_type_name(instance, name, limits);
    }
    for item in type_value.as_array().ok_or(SchemaError::InvalidSchema)? {
        let name = item.as_str().ok_or(SchemaError::InvalidSchema)?;
        if matches_type_name(instance, name, limits)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn matches_type_name(instance: &Value, name: &str, limits: &Limits) -> Result<bool, SchemaError> {
    match name {
        "null" => return Ok(instance.is_null()),
        "boolean" => return Ok(instance.is_boolean()),
        "object" => return Ok(instance.is_object()),
        "array" => return Ok(instance.is_array()),
        "string" => return Ok(instance.is_string()),
        "number" | "integer" => {}
        _ => return Ok(false),
    }
    let Some(number) = instance_number(instance, limits)? else {
        return Ok(false);
    };
    if name == "number" {
        return Ok(true);
    }
    Ok(number.is_integer())
}

fn string_value(value: &Value) -> Option<&str> {
    value.as_str()
}

fn json_equal(left: &Value, right: &Value, limits: &Limits) -> Result<bool, SchemaError> {
    if let Some(left_number) = instance_number(left, limits)? {
        let Some(right_number) = instance_number(right, limits)? else {
            return Ok(false);
        };
        return Ok(left_number.cmp(&right_number) == Ordering::Equal);
    }
    if instance_number(right, limits)?.is_some() {
        return Ok(false);
    }
    Ok(match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(left), Value::Bool(right)) => left == right,
        (Value::String(left), Value::String(right)) => left == right,
        (Value::Array(left), Value::Array(right)) => {
            if left.len() != right.len() {
                return Ok(false);
            }
            for (left_item, right_item) in left.iter().zip(right) {
                if !json_equal(left_item, right_item, limits)? {
                    return Ok(false);
                }
            }
            true
        }
        (Value::Object(left), Value::Object(right)) => {
            if left.len() != right.len() {
                return Ok(false);
            }
            for (key, left_value) in left {
                let Some(right_value) = right.get(key) else {
                    return Ok(false);
                };
                if !json_equal(left_value, right_value, limits)? {
                    return Ok(false);
                }
            }
            true
        }
        _ => false,
    })
}

fn valid_type_name(name: &str) -> bool {
    matches!(
        name,
        "null" | "boolean" | "object" | "array" | "number" | "string" | "integer"
    )
}

fn known_keyword(dialect: Dialect, keyword: &str) -> bool {
    const SHARED: &[&str] = &[
        "$schema",
        "$id",
        "$ref",
        "$comment",
        "type",
        "enum",
        "const",
        "multipleOf",
        "maximum",
        "exclusiveMaximum",
        "minimum",
        "exclusiveMinimum",
        "maxLength",
        "minLength",
        "pattern",
        "maxItems",
        "minItems",
        "uniqueItems",
        "maxProperties",
        "minProperties",
        "required",
        "items",
        "contains",
        "additionalProperties",
        "properties",
        "patternProperties",
        "propertyNames",
        "if",
        "then",
        "else",
        "allOf",
        "anyOf",
        "oneOf",
        "not",
        "title",
        "description",
        "default",
        "readOnly",
        "writeOnly",
        "examples",
        "format",
        "contentEncoding",
        "contentMediaType",
    ];
    const DRAFT_2020_ONLY: &[&str] = &[
        "$vocabulary",
        "$dynamicRef",
        "$anchor",
        "$dynamicAnchor",
        "$defs",
        "maxContains",
        "minContains",
        "dependentRequired",
        "prefixItems",
        "dependentSchemas",
        "unevaluatedItems",
        "unevaluatedProperties",
        "deprecated",
        "contentSchema",
    ];
    const DRAFT_7_ONLY: &[&str] = &["definitions", "additionalItems", "dependencies"];
    if SHARED.contains(&keyword) {
        return true;
    }
    match dialect {
        Dialect::Draft202012 => DRAFT_2020_ONLY.contains(&keyword),
        Dialect::Draft7 => DRAFT_7_ONLY.contains(&keyword),
    }
}

fn schema_map_keyword(dialect: Dialect, keyword: &str) -> bool {
    match dialect {
        Dialect::Draft202012 => matches!(
            keyword,
            "$defs" | "properties" | "patternProperties" | "dependentSchemas"
        ),
        Dialect::Draft7 => matches!(
            keyword,
            "definitions" | "properties" | "patternProperties" | "dependencies"
        ),
    }
}

fn keyword_contains_schemas(dialect: Dialect, keyword: &str) -> bool {
    if schema_map_keyword(dialect, keyword) {
        return true;
    }
    if matches!(
        keyword,
        "items"
            | "contains"
            | "additionalProperties"
            | "propertyNames"
            | "if"
            | "then"
            | "else"
            | "allOf"
            | "anyOf"
            | "oneOf"
            | "not"
    ) {
        return true;
    }
    match dialect {
        Dialect::Draft202012 => matches!(
            keyword,
            "prefixItems" | "unevaluatedItems" | "unevaluatedProperties" | "contentSchema"
        ),
        Dialect::Draft7 => keyword == "additionalItems",
    }
}

#[cfg(test)]
mod tests;
