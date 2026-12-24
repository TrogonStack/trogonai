//! Where a `$ref` inside a tool's JSON schema points, decided without I/O.
//!
//! Two rules hold the whole thing together. A reference that leaves the
//! document is refused rather than fetched, because fetching would let a tool
//! definition make the runtime open a network connection to an address of its choosing.
//! And indexing is bounded in depth, in node count and in URI length, because
//! the document was written by somebody else.

use serde_json::Value;

mod constants;
use constants::SYNTHETIC_ROOT_URI;

/// Which JSON Schema draft's identifier rules apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// Draft 2020-12: `$id` is a URI reference and anchors are their own keywords.
    Draft202012,
    /// Draft 7: `$id` may carry a plain-name fragment that names an anchor.
    Draft7,
}

/// The ceilings indexing and resolution stay under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// How deeply schemas may nest, and how many segments a pointer may have.
    pub max_depth: usize,
    /// How many schema nodes may be indexed.
    pub max_nodes: usize,
    /// The longest URI that may be built or resolved.
    pub max_uri_bytes: usize,
}

/// Why a schema could not be indexed, or a reference could not be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResolverError {
    /// The document is not a schema these rules can index.
    #[error("the schema does not follow the identifier rules of its dialect")]
    InvalidSchema,
    /// The document is past one of the limits.
    #[error("the schema is past an indexing limit")]
    LimitExceeded,
    /// The reference names a document that is not part of this schema.
    #[error("the reference points outside the schema, and nothing is fetched")]
    ExternalReference,
    /// The reference names a place inside this schema that is not there.
    #[error("the reference points nowhere inside the schema")]
    UnresolvedReference,
}

/// Whether an anchor is fixed to its resource or resolved against the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorKind {
    /// `$anchor`, or draft 7's plain-name `$id` fragment.
    Static,
    /// `$dynamicAnchor`, which the innermost dynamic scope may take over.
    Dynamic,
}

/// What a reference turned out to point at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolved<'schema> {
    /// The schema the reference names.
    pub schema: &'schema Value,
    /// The resource the schema lives in, which the next reference resolves against.
    pub resource_index: usize,
    /// Set when the reference landed on an anchor rather than a pointer.
    pub anchor_kind: Option<AnchorKind>,
    /// The anchor's name, when it landed on one.
    pub anchor_name: Option<&'schema str>,
}

#[derive(Debug)]
struct Resource<'schema> {
    uri: String,
    schema: &'schema Value,
}

#[derive(Debug)]
struct Anchor<'schema> {
    resource_index: usize,
    name: &'schema str,
    schema: &'schema Value,
    kind: AnchorKind,
}

/// An indexed schema document, ready to answer references.
#[derive(Debug)]
pub struct Resolver<'schema> {
    dialect: Dialect,
    limits: Limits,
    resources: Vec<Resource<'schema>>,
    anchors: Vec<Anchor<'schema>>,
    indexed_nodes: usize,
}

impl<'schema> Resolver<'schema> {
    /// Indexes every resource and anchor reachable from `root`.
    ///
    /// # Errors
    ///
    /// Returns [`ResolverError::InvalidSchema`] when two resources claim the
    /// same URI, when an anchor name is not a name, or when two anchors in one
    /// resource share a name, and [`ResolverError::LimitExceeded`] when the
    /// document is past `limits`.
    pub fn new(root: &'schema Value, dialect: Dialect, limits: Limits) -> Result<Self, ResolverError> {
        let mut resolver = Self {
            dialect,
            limits,
            resources: Vec::new(),
            anchors: Vec::new(),
            indexed_nodes: 0,
        };
        let root_uri = match resolver.schema_id(root) {
            Some(id) => resolver.resolve_identifier(SYNTHETIC_ROOT_URI, id)?,
            None => SYNTHETIC_ROOT_URI.to_owned(),
        };
        resolver.resources.push(Resource {
            uri: root_uri,
            schema: root,
        });
        resolver.index_schema(root, 0, 0, true)?;
        Ok(resolver)
    }

    /// The resource a reference at the top of the document resolves against.
    pub const fn root_resource(&self) -> usize {
        0
    }

    /// The resource `schema` establishes, or the one it inherits.
    ///
    /// # Errors
    ///
    /// Returns [`ResolverError::InvalidSchema`] when the schema declares an
    /// `$id` that indexing never registered.
    pub fn enter_resource(&self, schema: &'schema Value, inherited_resource: usize) -> Result<usize, ResolverError> {
        let is_reference =
            self.dialect == Dialect::Draft7 && schema.as_object().is_some_and(|it| it.contains_key("$ref"));
        if !schema.is_object() || self.schema_id(schema).is_none() || is_reference {
            return Ok(inherited_resource);
        }
        for (index, resource) in self.resources.iter().enumerate() {
            if same_object(schema, resource.schema) {
                return Ok(index);
            }
        }
        if self.dialect == Dialect::Draft7 && has_plain_name_identifier(schema) {
            return Ok(inherited_resource);
        }
        Err(ResolverError::InvalidSchema)
    }

    /// Resolves `reference` against the resource it was written in.
    ///
    /// # Errors
    pub fn resolve(&self, current_resource: usize, reference: &str) -> Result<Resolved<'schema>, ResolverError> {
        let Some(current) = self.resources.get(current_resource) else {
            return Err(ResolverError::InvalidSchema);
        };
        let absolute = resolve_uri(&current.uri, reference, self.limits.max_uri_bytes)?;
        let parts = split_uri(&absolute);
        let resource_index = self
            .find_resource(parts.document)
            .ok_or(ResolverError::ExternalReference)?;
        let resource = &self.resources[resource_index];
        let Some(fragment) = parts.fragment.filter(|it| !it.is_empty()) else {
            return Ok(Resolved {
                schema: resource.schema,
                resource_index,
                anchor_kind: None,
                anchor_name: None,
            });
        };
        if fragment.starts_with('/') {
            return Ok(Resolved {
                schema: resolve_pointer(resource.schema, fragment, &self.limits)?,
                resource_index,
                anchor_kind: None,
                anchor_name: None,
            });
        }
        let decoded = percent_decode(fragment.as_bytes())?;
        for anchor in &self.anchors {
            if anchor.resource_index == resource_index && anchor.name.as_bytes() == decoded {
                return Ok(Resolved {
                    schema: anchor.schema,
                    resource_index,
                    anchor_kind: Some(anchor.kind),
                    anchor_name: Some(anchor.name),
                });
            }
        }
        Err(ResolverError::UnresolvedReference)
    }

    /// The schema a `$dynamicAnchor` of `name` names inside `resource_index`.
    pub fn dynamic_anchor(&self, resource_index: usize, name: &str) -> Option<&'schema Value> {
        self.anchors
            .iter()
            .find(|anchor| {
                anchor.resource_index == resource_index && anchor.kind == AnchorKind::Dynamic && anchor.name == name
            })
            .map(|anchor| anchor.schema)
    }

    fn index_schema(
        &mut self,
        schema: &'schema Value,
        inherited_resource: usize,
        depth: usize,
        is_resource_root: bool,
    ) -> Result<(), ResolverError> {
        if depth > self.limits.max_depth {
            return Err(ResolverError::LimitExceeded);
        }
        self.indexed_nodes = self.indexed_nodes.checked_add(1).ok_or(ResolverError::LimitExceeded)?;
        if self.indexed_nodes > self.limits.max_nodes {
            return Err(ResolverError::LimitExceeded);
        }
        let Some(object) = schema.as_object() else {
            return Ok(());
        };
        if self.dialect == Dialect::Draft7 && object.contains_key("$ref") {
            return Ok(());
        }

        let mut resource_index = inherited_resource;
        if !is_resource_root && let Some(id) = self.schema_id(schema) {
            let base = self.resources[inherited_resource].uri.clone();
            let uri = self.resolve_identifier(&base, id)?;
            let is_plain_name_alias =
                uri == base && self.dialect == Dialect::Draft7 && has_plain_name_identifier(schema);
            if !is_plain_name_alias {
                if self.find_resource(&uri).is_some() {
                    return Err(ResolverError::InvalidSchema);
                }
                self.resources.push(Resource { uri, schema });
                resource_index = self.resources.len() - 1;
            }
        }

        match self.dialect {
            Dialect::Draft202012 => {
                self.index_anchor(schema, resource_index, "$anchor", AnchorKind::Static)?;
                self.index_anchor(schema, resource_index, "$dynamicAnchor", AnchorKind::Dynamic)?;
            }
            Dialect::Draft7 => self.index_identifier_anchor(schema, resource_index)?,
        }

        for (keyword, value) in object {
            if !keyword_contains_schemas(self.dialect, keyword) {
                continue;
            }
            match value {
                Value::Object(members) => {
                    if keyword_contains_schema_map(self.dialect, keyword) {
                        for (_, child) in members {
                            if self.dialect == Dialect::Draft7 && keyword == "dependencies" && child.is_array() {
                                continue;
                            }
                            self.index_schema(child, resource_index, depth + 1, false)?;
                        }
                    } else {
                        self.index_schema(value, resource_index, depth + 1, false)?;
                    }
                }
                Value::Array(items) => {
                    for child in items {
                        self.index_schema(child, resource_index, depth + 1, false)?;
                    }
                }
                Value::Bool(_) => self.index_schema(value, resource_index, depth + 1, false)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn index_anchor(
        &mut self,
        schema: &'schema Value,
        resource_index: usize,
        keyword: &str,
        kind: AnchorKind,
    ) -> Result<(), ResolverError> {
        let Some(value) = schema.as_object().and_then(|it| it.get(keyword)) else {
            return Ok(());
        };
        let Some(name) = value.as_str().filter(|it| valid_anchor_name(it)) else {
            return Err(ResolverError::InvalidSchema);
        };
        self.push_anchor(resource_index, name, schema, kind)
    }

    fn index_identifier_anchor(&mut self, schema: &'schema Value, resource_index: usize) -> Result<(), ResolverError> {
        let Some(id) = self.schema_id(schema) else {
            return Ok(());
        };
        let Some(hash) = id.find('#') else {
            return Ok(());
        };
        let name = &id[hash + 1..];
        if name.is_empty() {
            return Ok(());
        }
        if !valid_anchor_name(name) {
            return Err(ResolverError::InvalidSchema);
        }
        self.push_anchor(resource_index, name, schema, AnchorKind::Static)
    }

    fn push_anchor(
        &mut self,
        resource_index: usize,
        name: &'schema str,
        schema: &'schema Value,
        kind: AnchorKind,
    ) -> Result<(), ResolverError> {
        let taken = self
            .anchors
            .iter()
            .any(|anchor| anchor.resource_index == resource_index && anchor.name == name);
        if taken {
            return Err(ResolverError::InvalidSchema);
        }
        self.anchors.push(Anchor {
            resource_index,
            name,
            schema,
            kind,
        });
        Ok(())
    }

    fn resolve_identifier(&self, base: &str, identifier: &str) -> Result<String, ResolverError> {
        let absolute = resolve_uri(base, identifier, self.limits.max_uri_bytes)?;
        let parts = split_uri(&absolute);
        if let Some(fragment) = parts.fragment
            && !fragment.is_empty()
            && (self.dialect != Dialect::Draft7 || !valid_anchor_name(fragment))
        {
            return Err(ResolverError::InvalidSchema);
        }
        if parts.document.len() == absolute.len() {
            return Ok(absolute);
        }
        Ok(parts.document.to_owned())
    }

    fn find_resource(&self, uri: &str) -> Option<usize> {
        self.resources.iter().position(|it| it.uri == uri)
    }

    fn schema_id(&self, schema: &'schema Value) -> Option<&'schema str> {
        let object = schema.as_object()?;
        if self.dialect == Dialect::Draft7 && object.contains_key("$ref") {
            return None;
        }
        object.get("$id")?.as_str()
    }
}

#[derive(Debug, Clone, Copy)]
struct UriParts<'uri> {
    document: &'uri str,
    fragment: Option<&'uri str>,
}

fn split_uri(uri: &str) -> UriParts<'_> {
    match uri.find('#') {
        Some(hash) => UriParts {
            document: &uri[..hash],
            fragment: Some(&uri[hash + 1..]),
        },
        None => UriParts {
            document: uri,
            fragment: None,
        },
    }
}

/// A URI reference split into the five parts RFC 3986 resolves with.
#[derive(Debug, Default)]
struct UriReference<'text> {
    scheme: Option<&'text str>,
    authority: Option<&'text str>,
    path: &'text str,
    query: Option<&'text str>,
    fragment: Option<&'text str>,
}

fn parse_uri_reference(text: &str) -> UriReference<'_> {
    let mut rest = text;
    let mut reference = UriReference::default();
    if let Some(hash) = rest.find('#') {
        reference.fragment = Some(&rest[hash + 1..]);
        rest = &rest[..hash];
    }
    if let Some(mark) = rest.find('?') {
        reference.query = Some(&rest[mark + 1..]);
        rest = &rest[..mark];
    }
    if let Some(colon) = rest.find(':')
        && is_scheme(&rest[..colon])
    {
        reference.scheme = Some(&rest[..colon]);
        rest = &rest[colon + 1..];
    }
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find('/').unwrap_or(after.len());
        reference.authority = Some(&after[..end]);
        rest = &after[end..];
    }
    reference.path = rest;
    reference
}

fn is_scheme(candidate: &str) -> bool {
    let mut bytes = candidate.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// RFC 3986 section 5.3, reassembling what section 5.2.2 decided.
fn render_uri(
    scheme: &str,
    authority: Option<&str>,
    path: &str,
    query: Option<&str>,
    fragment: Option<&str>,
) -> String {
    let mut out = String::with_capacity(scheme.len() + path.len() + 8);
    out.push_str(scheme);
    out.push(':');
    if let Some(authority) = authority {
        out.push_str("//");
        out.push_str(authority);
    }
    out.push_str(path);
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

/// RFC 3986 section 5.2.4.
fn remove_dot_segments(path: &str) -> String {
    let mut output: Vec<&str> = Vec::new();
    let mut trailing_slash = false;
    for segment in path.split('/') {
        match segment {
            "." => trailing_slash = true,
            ".." => {
                output.pop();
                trailing_slash = true;
            }
            _ => {
                output.push(segment);
                trailing_slash = false;
            }
        }
    }
    let mut result = output.join("/");
    if trailing_slash && !result.is_empty() && !result.ends_with('/') {
        result.push('/');
    }
    if path.starts_with('/') && !result.starts_with('/') {
        result.insert(0, '/');
    }
    result
}

/// RFC 3986 section 5.2.3.
fn merge_paths(base_authority: Option<&str>, base_path: &str, reference_path: &str) -> String {
    if base_authority.is_some() && base_path.is_empty() {
        return format!("/{reference_path}");
    }
    match base_path.rfind('/') {
        Some(slash) => format!("{}{reference_path}", &base_path[..=slash]),
        None => reference_path.to_owned(),
    }
}

/// RFC 3986 section 5.2.2, resolving `reference` against an absolute `base_text`.
fn resolve_uri(base_text: &str, reference: &str, max_uri_bytes: usize) -> Result<String, ResolverError> {
    if base_text.len() > max_uri_bytes || reference.len() > max_uri_bytes {
        return Err(ResolverError::LimitExceeded);
    }
    let base = parse_uri_reference(base_text);
    let Some(base_scheme) = base.scheme else {
        return Err(ResolverError::InvalidSchema);
    };
    let target = parse_uri_reference(reference);

    let rendered = if let Some(scheme) = target.scheme {
        render_uri(
            scheme,
            target.authority,
            &remove_dot_segments(target.path),
            target.query,
            target.fragment,
        )
    } else if target.authority.is_some() {
        render_uri(
            base_scheme,
            target.authority,
            &remove_dot_segments(target.path),
            target.query,
            target.fragment,
        )
    } else if target.path.is_empty() {
        render_uri(
            base_scheme,
            base.authority,
            base.path,
            target.query.or(base.query),
            target.fragment,
        )
    } else {
        let path = if target.path.starts_with('/') {
            remove_dot_segments(target.path)
        } else {
            remove_dot_segments(&merge_paths(base.authority, base.path, target.path))
        };
        render_uri(base_scheme, base.authority, &path, target.query, target.fragment)
    };
    if rendered.len() > max_uri_bytes {
        return Err(ResolverError::LimitExceeded);
    }
    Ok(rendered)
}

fn resolve_pointer<'schema>(
    resource: &'schema Value,
    fragment: &str,
    limits: &Limits,
) -> Result<&'schema Value, ResolverError> {
    let mut current = resource;
    let mut count = 0_usize;
    for raw_segment in fragment[1..].split('/') {
        count = count.checked_add(1).ok_or(ResolverError::LimitExceeded)?;
        if count > limits.max_depth {
            return Err(ResolverError::LimitExceeded);
        }
        let decoded_percent = percent_decode(raw_segment.as_bytes())?;
        let segment = decode_pointer_segment(&decoded_percent)?;
        current = match current {
            Value::Object(members) => members
                .iter()
                .find(|(key, _)| key.as_bytes() == segment)
                .map(|(_, value)| value)
                .ok_or(ResolverError::UnresolvedReference)?,
            Value::Array(items) => {
                if segment.len() > 1 && segment[0] == b'0' {
                    return Err(ResolverError::UnresolvedReference);
                }
                let index = std::str::from_utf8(&segment)
                    .ok()
                    .and_then(|text| text.parse::<usize>().ok())
                    .ok_or(ResolverError::UnresolvedReference)?;
                items.get(index).ok_or(ResolverError::UnresolvedReference)?
            }
            _ => return Err(ResolverError::UnresolvedReference),
        };
    }
    Ok(current)
}

fn percent_decode(raw: &[u8]) -> Result<Vec<u8>, ResolverError> {
    let mut decoded = Vec::with_capacity(raw.len());
    let mut read = 0;
    while read < raw.len() {
        if raw[read] == b'%' {
            if read + 2 >= raw.len() {
                return Err(ResolverError::UnresolvedReference);
            }
            let digits =
                std::str::from_utf8(&raw[read + 1..read + 3]).map_err(|_| ResolverError::UnresolvedReference)?;
            decoded.push(u8::from_str_radix(digits, 16).map_err(|_| ResolverError::UnresolvedReference)?);
            read += 3;
        } else {
            decoded.push(raw[read]);
            read += 1;
        }
    }
    Ok(decoded)
}

fn decode_pointer_segment(raw: &[u8]) -> Result<Vec<u8>, ResolverError> {
    let mut output = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        if raw[index] != b'~' {
            output.push(raw[index]);
            index += 1;
            continue;
        }
        if index + 1 >= raw.len() {
            return Err(ResolverError::UnresolvedReference);
        }
        output.push(match raw[index + 1] {
            b'0' => b'~',
            b'1' => b'/',
            _ => return Err(ResolverError::UnresolvedReference),
        });
        index += 2;
    }
    Ok(output)
}

fn has_plain_name_identifier(schema: &Value) -> bool {
    schema
        .as_object()
        .and_then(|object| object.get("$id"))
        .and_then(Value::as_str)
        .and_then(|id| id.find('#').map(|hash| &id[hash + 1..]))
        .is_some_and(|name| !name.is_empty())
}

/// Whether two schemas are the same node, not merely equal documents.
fn same_object(left: &Value, right: &Value) -> bool {
    left.is_object() && right.is_object() && std::ptr::eq(left, right)
}

fn valid_anchor_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

pub(crate) fn keyword_contains_schema_map(dialect: Dialect, keyword: &str) -> bool {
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

pub(crate) fn keyword_contains_schemas(dialect: Dialect, keyword: &str) -> bool {
    if keyword_contains_schema_map(dialect, keyword) {
        return true;
    }
    if dialect == Dialect::Draft202012
        && matches!(
            keyword,
            "prefixItems" | "unevaluatedItems" | "unevaluatedProperties" | "contentSchema"
        )
    {
        return true;
    }
    if dialect == Dialect::Draft7 && keyword == "additionalItems" {
        return true;
    }
    matches!(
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
    )
}

#[cfg(test)]
mod tests;
