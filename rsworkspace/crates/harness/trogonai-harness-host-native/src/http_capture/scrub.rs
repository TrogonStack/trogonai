use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, Write};

use serde_json::Value;

use super::records::{invalid, read_records};
use super::schema::{Event, Failure, Payload, Record};

mod constants;
use constants::REDACTED;

/// Fixture export policy. Known sensitive JSON fields, all non-protocol
/// headers, URL user information, and query values are always removed.
/// Add deployment-specific secrets and identifiers with [`Self::redact`].
#[derive(Default, Clone)]
pub struct ScrubPolicy {
    literals: BTreeSet<String>,
}

impl ScrubPolicy {
    /// Adds a literal wherever it appears, including inside prose and errors.
    #[must_use]
    pub fn redact(mut self, value: impl Into<String>) -> Self {
        let value = value.into();
        if !value.is_empty() {
            self.literals.insert(value);
        }
        self
    }

    fn replace(&self, text: &str) -> String {
        let mut literals = self.literals.iter().collect::<Vec<_>>();
        literals.sort_by_key(|value| std::cmp::Reverse(value.len()));
        let mut remaining = text;
        let mut result = String::new();
        while let Some((index, literal)) = literals
            .iter()
            .filter(|literal| !literal.is_empty())
            .filter_map(|literal| remaining.find(literal.as_str()).map(|index| (index, literal)))
            .min_by_key(|(index, literal)| (*index, std::cmp::Reverse(literal.len())))
        {
            result.push_str(&remaining[..index]);
            result.push_str(REDACTED);
            remaining = &remaining[index + literal.len()..];
        }
        result.push_str(remaining);
        result
    }

    fn collect_value(&mut self, value: &Value) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    if sensitive(key) {
                        self.collect_strings(value);
                    }
                    self.collect_value(value);
                }
            }
            Value::Array(values) => {
                for value in values {
                    self.collect_value(value);
                }
            }
            _ => {}
        }
    }

    fn collect_strings(&mut self, value: &Value) {
        match value {
            Value::String(value) if !value.is_empty() => {
                self.literals.insert(value.clone());
            }
            Value::Array(values) => {
                for value in values {
                    self.collect_strings(value);
                }
            }
            Value::Object(fields) => {
                for value in fields.values() {
                    self.collect_strings(value);
                }
            }
            _ => {}
        }
    }

    fn scrub_value(&self, value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    if sensitive(key) {
                        *value = Value::String(REDACTED.into());
                    } else {
                        self.scrub_value(value);
                    }
                }
            }
            Value::Array(values) => {
                for value in values {
                    self.scrub_value(value);
                }
            }
            Value::String(text) => *text = self.replace(text),
            _ => {}
        }
    }

    fn scrub_bytes(&self, bytes: &[u8]) -> io::Result<Vec<u8>> {
        transform_payload(bytes, |value| {
            self.scrub_value(value);
            Ok(())
        })
    }

    fn collect_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        transform_payload(bytes, |value| {
            self.collect_value(value);
            Ok(())
        })?;
        Ok(())
    }

    fn collect_headers(&mut self, headers: &BTreeMap<String, String>) {
        for (name, value) in headers {
            if !safe_header(name) && !value.is_empty() {
                self.literals.insert(value.clone());
                if (name.eq_ignore_ascii_case("authorization") || name.eq_ignore_ascii_case("proxy-authorization"))
                    && let Some((_, token)) = value.split_once(' ')
                {
                    self.literals.insert(token.into());
                }
                if name.eq_ignore_ascii_case("cookie") || name.eq_ignore_ascii_case("set-cookie") {
                    for pair in value.split(';') {
                        if let Some((_, value)) = pair.trim().split_once('=')
                            && !value.is_empty()
                        {
                            self.literals.insert(value.into());
                        }
                    }
                }
            }
        }
    }

    fn collect_url(&mut self, raw: &str) -> io::Result<()> {
        let url = url::Url::parse(raw).map_err(io::Error::other)?;
        for value in [Some(url.username()), url.password(), url.fragment()]
            .into_iter()
            .flatten()
        {
            self.collect_url_component(value);
        }
        for (_, value) in url.query_pairs() {
            if !value.is_empty() {
                self.literals.insert(value.into_owned());
            }
        }
        if let Some(segments) = url.path_segments() {
            let mut previous = "";
            for segment in segments {
                if matches!(
                    previous,
                    "accounts" | "organizations" | "orgs" | "tenants" | "users" | "projects"
                ) {
                    self.collect_url_component(segment);
                }
                previous = segment;
            }
        }
        Ok(())
    }

    fn collect_url_component(&mut self, value: &str) {
        if value.is_empty() {
            return;
        }
        self.literals.insert(value.into());
        let query = format!("value={}", value.replace('+', "%2B"));
        if let Some((_, decoded)) = url::form_urlencoded::parse(query.as_bytes()).next() {
            self.literals.insert(decoded.into_owned());
        }
    }

    pub(super) fn scrub_request(&self, event: &mut Event) -> io::Result<()> {
        if let Event::Request {
            path, headers, payload, ..
        } = event
        {
            let mut policy = self.clone();
            policy.collect_headers(headers);
            policy.collect_url(path)?;
            policy.collect_bytes(&payload.bytes()?)?;
            *path = scrub_url(path, &policy)?;
            scrub_headers(headers, &policy);
            *payload = Payload::new(&policy.scrub_bytes(&payload.bytes()?)?);
        }
        Ok(())
    }
}

fn safe_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        // The Anthropic version and beta names are public protocol
        // constants. Treated as secrets, the version date would be masked
        // wherever it appears in a recorded body.
        "content-type" | "accept" | "retry-after" | "anthropic-version" | "anthropic-beta"
    )
}

fn scrub_headers(headers: &mut BTreeMap<String, String>, policy: &ScrubPolicy) {
    *headers = std::mem::take(headers)
        .into_iter()
        .filter(|(name, _)| safe_header(name))
        .map(|(name, value)| (name.to_ascii_lowercase(), policy.replace(&value)))
        .collect();
}

fn sensitive(key: &str) -> bool {
    let key = key
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect::<String>();
    matches!(
        key.as_str(),
        "authorization"
            | "r-key01"
            | "key"
            | "token"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "password"
            | "secret"
            | "clientsecret"
            | "cookie"
            | "setcookie"
            | "account"
            | "accountid"
            | "accountidentifier"
            | "organization"
            | "organizationid"
            | "orgid"
            | "projectid"
            | "tenant"
            | "tenantid"
            | "userid"
            | "user"
            | "email"
            | "emailaddress"
    ) || key.starts_with("account")
        || key.starts_with("organization")
        || key.starts_with("tenant")
        || key.ends_with("accountid")
        || key.ends_with("r-key01")
        || key.ends_with("accesstoken")
}

fn scrub_url(raw: &str, policy: &ScrubPolicy) -> io::Result<String> {
    let mut url = url::Url::parse(raw).map_err(io::Error::other)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid("capture URL is not HTTP"));
    }
    url.set_username("").map_err(|()| invalid("invalid URL username"))?;
    url.set_password(None).map_err(|()| invalid("invalid URL password"))?;
    url.set_fragment(None);
    let names = url.query_pairs().map(|(key, _)| key.into_owned()).collect::<Vec<_>>();
    if !names.is_empty() {
        url.query_pairs_mut()
            .clear()
            .extend_pairs(names.iter().map(|name| (name, REDACTED)));
    }
    Ok(policy.replace(url.as_str()))
}

fn transform_payload(bytes: &[u8], mut transform: impl FnMut(&mut Value) -> io::Result<()>) -> io::Result<Vec<u8>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if let Ok(mut value) = serde_json::from_slice::<Value>(bytes) {
        transform(&mut value)?;
        return serde_json::to_vec(&value).map_err(io::Error::other);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("binary payload requires manual sanitization"))?;
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut output = String::new();
    let mut saw_data = false;
    for block in normalized.split("\n\n") {
        if block.trim().is_empty() {
            continue;
        }
        let data = block
            .lines()
            .filter_map(|line| {
                line.strip_prefix("data:")
                    .map(|text| text.strip_prefix(' ').unwrap_or(text))
            })
            .collect::<Vec<_>>()
            .join("\n");
        if data.is_empty() {
            continue;
        }
        saw_data = true;
        output.push_str("data: ");
        if data.trim() == "[DONE]" {
            output.push_str("[DONE]");
        } else {
            let mut value: Value = serde_json::from_str(&data)
                .map_err(|_| invalid("unstructured or incomplete SSE payload requires manual sanitization"))?;
            transform(&mut value)?;
            output.push_str(&serde_json::to_string(&value).map_err(io::Error::other)?);
        }
        output.push_str("\n\n");
    }
    if !saw_data {
        return Err(invalid("unstructured payload requires manual sanitization"));
    }
    Ok(output.into_bytes())
}

fn response_bytes(records: &[Record]) -> io::Result<BTreeMap<u64, Vec<u8>>> {
    let mut bodies = BTreeMap::<u64, Vec<u8>>::new();
    for record in records {
        if let Event::Chunk { payload } = &record.event {
            bodies
                .entry(record.request_index)
                .or_default()
                .extend_from_slice(&payload.bytes()?);
        }
    }
    Ok(bodies)
}

/// Exports structurally scrubbed JSON/SSE captures, learning sensitive values
/// before rewriting any record so reflected secrets and split chunks are covered.
/// Binary, unstructured and incomplete payloads require manual sanitization.
/// Review remaining prompt and response prose before publishing the output.
pub fn scrub_recording(reader: impl BufRead, mut writer: impl Write, policy: &ScrubPolicy) -> io::Result<()> {
    let mut records = read_records(reader)?;
    let mut policy = policy.clone();
    let bodies = response_bytes(&records)?;
    for record in &records {
        match &record.event {
            Event::Request {
                path, headers, payload, ..
            } => {
                policy.collect_headers(headers);
                policy.collect_url(path)?;
                policy.collect_bytes(&payload.bytes()?)?;
            }
            Event::Response { headers, .. } => policy.collect_headers(headers),
            _ => {}
        }
    }
    for bytes in bodies.values() {
        policy.collect_bytes(bytes)?;
    }
    let mut scrubbed = bodies
        .into_iter()
        .map(|(index, bytes)| Ok((index, policy.scrub_bytes(&bytes)?)))
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    let mut last_chunks = BTreeMap::new();
    for (index, record) in records.iter().enumerate() {
        if matches!(record.event, Event::Chunk { .. }) {
            last_chunks.insert(record.request_index, index);
        }
    }
    for (index, record) in records.iter_mut().enumerate() {
        match &mut record.event {
            Event::Request { .. } => policy.scrub_request(&mut record.event)?,
            Event::Response { headers, .. } => scrub_headers(headers, &policy),
            Event::Chunk { payload } => {
                let bytes = scrubbed.get_mut(&record.request_index).expect("collected response");
                let length = if last_chunks[&record.request_index] == index {
                    bytes.len()
                } else {
                    record.payload_bytes.min(bytes.len())
                };
                *payload = Payload::new(&bytes.drain(..length).collect::<Vec<_>>());
            }
            Event::RequestError { error } | Event::BodyError { error } => match error {
                Failure::Transport { message, .. } | Failure::InvalidRequest { message } => *message = REDACTED.into(),
                _ => {}
            },
            _ => {}
        }
        record.scrubbed = true;
        record.observed_unix_ns = 0;
        record.elapsed_ns = 0;
        record.payload_bytes = record.event.payload_bytes()?;
    }
    // Complete every fallible transform before releasing the first output byte.
    let mut output = Vec::new();
    for record in records {
        serde_json::to_writer(&mut output, &record).map_err(io::Error::other)?;
        output.push(b'\n');
    }
    writer.write_all(&output)?;
    writer.flush()
}
