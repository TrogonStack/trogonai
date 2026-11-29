use std::collections::BTreeSet;

use serde::Deserialize;
use trogonai_harness_tools::url_policy::{ValidatedUrl, normalize};
use zeroize::Zeroizing;

use crate::EgressError;

/// Whether requests outside the allow-list are refused or counted as warnings.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PolicyMode {
    /// Refuse requests outside the allow-list.
    #[default]
    Enforce,
    /// Permit public HTTPS outside the allow-list, without widening secret scope.
    Warn,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default)]
    mode: PolicyMode,
    rules: Vec<RuleFile>,
    #[serde(default)]
    secrets: Vec<SecretFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    origin: String,
    methods: Vec<String>,
    path_prefix: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretFile {
    placeholder: String,
    env: String,
    origin: String,
    methods: Vec<String>,
    path_prefix: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Origin {
    host: String,
    port: u16,
}

impl Origin {
    fn of(url: &ValidatedUrl) -> Self {
        Self {
            host: url.canonical_host().into(),
            port: url.port(),
        }
    }
}

struct Rule {
    origin: Origin,
    methods: BTreeSet<String>,
    path_prefix: String,
}

impl Rule {
    fn parse(file: RuleFile) -> Result<Self, EgressError> {
        let target = Target::parse(&file.origin)?;
        if target.url.path_query() != "/" || file.origin.contains(['?', '#']) {
            return Err(EgressError::Configuration("rule origin must have no path or query"));
        }
        if file.methods.is_empty() || file.methods.iter().any(|method| !valid_method(method)) {
            return Err(EgressError::Configuration(
                "rule methods must be supported uppercase HTTP methods",
            ));
        }
        validate_path(&file.path_prefix)?;
        if file.path_prefix.contains(['?', '#']) {
            return Err(EgressError::Configuration(
                "path prefix cannot contain query or fragment",
            ));
        }
        Ok(Self {
            origin: Origin::of(&target.url),
            methods: file.methods.into_iter().collect(),
            path_prefix: file.path_prefix,
        })
    }

    fn matches(&self, target: &Target, method: &str) -> bool {
        self.origin == target.origin
            && self.methods.contains(method)
            && (target.path == self.path_prefix
                || (target.path.starts_with(&self.path_prefix)
                    && (self.path_prefix.ends_with('/')
                        || target.path.as_bytes().get(self.path_prefix.len()) == Some(&b'/'))))
    }
}

struct Secret {
    placeholder: String,
    value: Zeroizing<String>,
    rule: Rule,
}

/// Validated egress rules and host-only secret values. No `Debug` or serialization
/// implementation is provided because the values must stay outside guest state.
pub struct EgressConfig {
    mode: PolicyMode,
    rules: Vec<Rule>,
    secrets: Vec<Secret>,
}

impl EgressConfig {
    /// Loads a bounded policy using environment names resolved by the host.
    /// Missing/empty secrets, ambiguous placeholders, and unknown fields fail closed.
    pub fn from_json(json: &str, resolve_secret: impl Fn(&str) -> Option<String>) -> Result<Self, EgressError> {
        if json.len() > 128 * 1024 {
            return Err(EgressError::Configuration("policy exceeds 128 KiB"));
        }
        let file: ConfigFile =
            serde_json::from_str(json).map_err(|_| EgressError::Configuration("invalid policy JSON"))?;
        if file.rules.len() > 256 || file.secrets.len() > 64 {
            return Err(EgressError::Configuration("too many policy rules or secret bindings"));
        }
        let rules = file.rules.into_iter().map(Rule::parse).collect::<Result<Vec<_>, _>>()?;
        let mut placeholders = BTreeSet::new();
        let mut secrets = Vec::new();
        for secret in file.secrets {
            let Some(name) = secret
                .placeholder
                .strip_prefix("{{TROGONAI_SECRET_")
                .and_then(|text| text.strip_suffix("}}"))
            else {
                return Err(EgressError::Configuration("invalid secret placeholder"));
            };
            if name.is_empty()
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
                || !placeholders.insert(secret.placeholder.clone())
            {
                return Err(EgressError::Configuration("invalid or duplicate secret placeholder"));
            }
            if secret.env.is_empty()
                || !secret
                    .env
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                return Err(EgressError::Configuration("invalid secret environment reference"));
            }
            let value =
                resolve_secret(&secret.env).ok_or(EgressError::Configuration("missing secret environment value"))?;
            if value.is_empty() || value.len() > 16 * 1024 || value.contains(['\r', '\n', '\0']) {
                return Err(EgressError::Configuration("invalid secret environment value"));
            }
            secrets.push(Secret {
                placeholder: secret.placeholder,
                value: Zeroizing::new(value),
                rule: Rule::parse(RuleFile {
                    origin: secret.origin,
                    methods: secret.methods,
                    path_prefix: secret.path_prefix,
                })?,
            });
        }
        Ok(Self {
            mode: file.mode,
            rules,
            secrets,
        })
    }

    pub(crate) fn authorize(&self, target: &Target, method: &str) -> Result<bool, EgressError> {
        if !valid_method(method) {
            return Err(EgressError::Denied);
        }
        if self.rules.iter().any(|rule| rule.matches(target, method)) {
            return Ok(false);
        }
        if self.mode == PolicyMode::Warn {
            Ok(true)
        } else {
            Err(EgressError::Denied)
        }
    }

    pub(crate) fn substitute(&self, target: &Target, method: &str, bytes: &[u8]) -> Result<Vec<u8>, EgressError> {
        let marker = b"{{TROGONAI_SECRET_";
        let mut output = Vec::new();
        let mut remaining = bytes;
        while let Some(start) = remaining.windows(marker.len()).position(|part| part == marker) {
            output.extend_from_slice(&remaining[..start]);
            let tail = &remaining[start..];
            let end = tail
                .windows(2)
                .position(|part| part == b"}}")
                .ok_or(EgressError::SecretScope)?
                + 2;
            let secret = self
                .secrets
                .iter()
                .find(|secret| secret.placeholder.as_bytes() == &tail[..end])
                .ok_or(EgressError::SecretScope)?;
            if !secret.rule.matches(target, method) {
                return Err(EgressError::SecretScope);
            }
            output.extend_from_slice(secret.value.as_bytes());
            if output.len() > crate::MAX_BODY_BYTES {
                return Err(EgressError::Limit);
            }
            remaining = &tail[end..];
        }
        output.extend_from_slice(remaining);
        if output.len() > crate::MAX_BODY_BYTES {
            return Err(EgressError::Limit);
        }
        Ok(output)
    }

    pub(crate) fn redact_response(&self, bytes: Vec<u8>) -> Result<Vec<u8>, EgressError> {
        self.secrets.iter().try_fold(bytes, |bytes, secret| {
            replace_bytes(&bytes, secret.value.as_bytes(), secret.placeholder.as_bytes())
        })
    }
}

fn replace_bytes(bytes: &[u8], needle: &[u8], replacement: &[u8]) -> Result<Vec<u8>, EgressError> {
    let mut output = Vec::new();
    let mut rest = bytes;
    while let Some(index) = rest.windows(needle.len()).position(|part| part == needle) {
        output.extend_from_slice(&rest[..index]);
        output.extend_from_slice(replacement);
        if output.len() > crate::MAX_RESPONSE_BYTES {
            return Err(EgressError::Limit);
        }
        rest = &rest[index + needle.len()..];
    }
    output.extend_from_slice(rest);
    if output.len() > crate::MAX_RESPONSE_BYTES {
        return Err(EgressError::Limit);
    }
    Ok(output)
}

fn valid_method(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS")
}

pub(crate) struct Target {
    pub url: ValidatedUrl,
    pub origin: Origin,
    pub path: String,
}

impl Target {
    pub fn parse(raw: &str) -> Result<Self, EgressError> {
        if !raw.starts_with("https://") || raw.contains("{{TROGONAI_SECRET_") {
            return Err(EgressError::Denied);
        }
        let validated = normalize(raw).map_err(|_| EgressError::Denied)?;
        let path = validated.path_query().split('?').next().unwrap_or("/");
        validate_path(path)?;
        let canonical = url::Url::parse(validated.retrieval_url()).map_err(|_| EgressError::Denied)?;
        if canonical.path() != path {
            return Err(EgressError::Denied);
        }
        Ok(Self {
            origin: Origin::of(&validated),
            path: path.into(),
            url: validated,
        })
    }
}

fn validate_path(path: &str) -> Result<(), EgressError> {
    let lower = path.to_ascii_lowercase();
    if !path.starts_with('/')
        || path.contains('\\')
        || ["%2e", "%2f", "%5c", "%25"].iter().any(|escape| lower.contains(escape))
        || path.split('/').any(|part| matches!(part, "." | ".."))
    {
        return Err(EgressError::Configuration("ambiguous path encoding is not allowed"));
    }
    Ok(())
}
