//! Replays `tests/parity/config_format.json` through the port.

use serde_json::Value;
use trogonai_harness_config::{Auth, ContextLimitError, Limit, MaxAgentSteps, ParseError, Registry, parse_override};
use trogonai_harness_contracts::{PermissionAction, PermissionMode};
use trogonai_harness_types::ProviderId;

const FIXTURE: &str = include_str!("parity/config_format.json");

struct Case<'a> {
    index: usize,
    value: &'a Value,
}

impl Case<'_> {
    fn function(&self) -> &str {
        self.str_field("function")
    }

    fn input(&self) -> &str {
        self.str_field("input")
    }

    fn str_field(&self, name: &str) -> &str {
        self.value
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("case {} lacks string field {name}", self.index))
    }

    fn output(&self) -> Option<&str> {
        self.value.get("output").and_then(Value::as_str)
    }

    fn output_null(&self) -> bool {
        self.value.get("output_null").and_then(Value::as_bool).unwrap_or(false)
    }

    fn error_name(&self) -> Option<&str> {
        self.value.get("error_name").and_then(Value::as_str)
    }
}

fn assert_word(index: usize, actual: Option<&str>, case: &Case<'_>) {
    if case.output_null() {
        assert!(actual.is_none(), "case {index}: an invalid fixture was accepted");
    } else {
        assert_eq!(actual, case.output(), "case {index}");
    }
}

fn limit_error_name(error: &ContextLimitError) -> &'static str {
    match error {
        ContextLimitError::Malformed(_) => "InvalidContextLimitOverride",
        ContextLimitError::UnknownName(_) => "UnknownContextLimit",
        ContextLimitError::NotALimit(_) => "InvalidContextLimitValue",
        ContextLimitError::NotAnObject => "InvalidContextLimitsType",
    }
}

fn provider_error_name(error: &ParseError) -> &'static str {
    match error {
        ParseError::InvalidJson => "InvalidJson",
        ParseError::DuplicateField => "DuplicateField",
        ParseError::LimitExceeded => "LimitExceeded",
        ParseError::InvalidObject => "InvalidObject",
        ParseError::UnknownField => "UnknownField",
        ParseError::MissingField => "MissingField",
        ParseError::InvalidProviderId => "InvalidProviderId",
        ParseError::ReservedProviderId => "ReservedProviderId",
        ParseError::InvalidProtocol => "InvalidProtocol",
        ParseError::InvalidBaseUrl => "InvalidBaseUrl",
        ParseError::InsecureBaseUrl => "InsecureBaseUrl",
        ParseError::InvalidAuth => "InvalidAuth",
        ParseError::InvalidEnvironmentName => "InvalidEnvironmentName",
        ParseError::InvalidToolChoiceMode => "InvalidToolChoiceMode",
        ParseError::InvalidSystemMessages => "InvalidSystemMessages",
        ParseError::InvalidReasoningEffort => "InvalidReasoningEffort",
        ParseError::InvalidModelId => "InvalidModelId",
        ParseError::InvalidModelMetadata => "InvalidModelMetadata",
        // The reference fixtures predate the Anthropic Messages protocol and
        // hold no case that can produce these.
        ParseError::InvalidAnthropicVersion => "InvalidAnthropicVersion",
        ParseError::InvalidThinkingBinding => "InvalidThinkingBinding",
        ParseError::InvalidCacheTtl => "InvalidCacheTtl",
        ParseError::AuthNotSupportedByProtocol => "AuthNotSupportedByProtocol",
        // Newer than the reference fixtures, like the two above.
        ParseError::InvalidFallbackModels => "InvalidFallbackModels",
        ParseError::InvalidRequestInterval => "InvalidRequestInterval",
        ParseError::InvalidListModels => "InvalidListModels",
        ParseError::InvalidUnknownOutcome => "InvalidUnknownOutcome",
        ParseError::InvalidPlanUsage => "InvalidPlanUsage",
        ParseError::InvalidSessionHeader => "InvalidSessionHeader",
        ParseError::OwnedSessionHeader => "OwnedSessionHeader",
    }
}

fn replay(case: &Case<'_>) {
    match case.function() {
        "parsePermissionMode" => {
            let parsed = PermissionMode::parse(case.input()).map(PermissionMode::label);
            assert_word(case.index, parsed, case);
        }
        "parsePermissionAction" => {
            let parsed = PermissionAction::parse(case.input()).map(PermissionAction::label);
            assert_word(case.index, parsed, case);
        }
        "parseOverride" => match parse_override(case.input()) {
            Ok(parsed) => {
                assert_eq!(parsed.name.key(), case.str_field("output"), "case {}", case.index);
                let off = case.value.get("output_bool").and_then(Value::as_bool).unwrap_or(false);
                match parsed.limit {
                    Limit::Off => assert!(off, "case {}", case.index),
                    Limit::Bytes(bytes) => {
                        assert!(!off, "case {}", case.index);
                        let expected = case.value["output_count"].as_u64().expect("output_count");
                        assert_eq!(u64::try_from(bytes).expect("bytes fit u64"), expected);
                    }
                }
            }
            Err(error) => {
                let name = case
                    .error_name()
                    .unwrap_or_else(|| panic!("case {}: port refused, reference accepted", case.index));
                assert_eq!(limit_error_name(&error), name, "case {}", case.index);
            }
        },
        "parseProviderId" => {
            let parsed = ProviderId::parse(case.input()).map(|provider| provider.label().to_owned());
            assert_word(case.index, parsed.as_deref(), case);
        }
        "parseMaxAgentSteps" => {
            let parsed = MaxAgentSteps::parse(case.input());
            if case.output_null() {
                assert!(parsed.is_none(), "case {}", case.index);
            } else {
                let count = parsed.expect("reference parsed a step cap").count();
                let expected = case.value["output_count"].as_u64().expect("output_count");
                assert_eq!(u64::try_from(count).expect("count fits u64"), expected);
            }
        }
        "parseProviders" => match Registry::parse_json(case.input()) {
            Ok(registry) => {
                let expected = case.value["providers"].as_array().expect("providers");
                assert_eq!(registry.definitions.len(), expected.len(), "case {}", case.index);
                for (definition, row) in registry.definitions.iter().zip(expected) {
                    assert_eq!(definition.id, row["id"].as_str().expect("id"));
                    assert_eq!(definition.base_url, row["base_url"].as_str().expect("base_url"));
                    match &definition.auth {
                        Auth::None => assert_eq!(row["auth"], "none"),
                        Auth::Bearer(env) => {
                            assert_eq!(row["auth"], "bearer");
                            assert_eq!(row["env"].as_str(), Some(env.as_str()));
                        }
                        Auth::ApiKeyHeader(env) => {
                            assert_eq!(row["auth"], "x-api-key");
                            assert_eq!(row["env"].as_str(), Some(env.as_str()));
                        }
                    }
                }
            }
            Err(error) => {
                let name = case
                    .error_name()
                    .unwrap_or_else(|| panic!("case {}: port refused, reference accepted", case.index));
                assert_eq!(provider_error_name(&error), name, "case {}", case.index);
            }
        },
        other => panic!("case {}: unknown function {other}", case.index),
    }
}

#[test]
fn the_fixture_records_its_source_commit() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture is JSON");
    assert_eq!(fixture["unit"], "config_format");
    assert!(
        fixture["source_commit"]
            .as_str()
            .is_some_and(|commit| commit.len() == 40),
        "fixture records its source commit"
    );
    assert!(fixture["cases"].as_array().is_some_and(|cases| !cases.is_empty()));
}

#[test]
fn every_case_matches_the_conformance_fixture() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture is JSON");
    let cases = fixture["cases"].as_array().expect("fixture has a cases array");
    for (index, value) in cases.iter().enumerate() {
        replay(&Case { index, value });
    }
}
