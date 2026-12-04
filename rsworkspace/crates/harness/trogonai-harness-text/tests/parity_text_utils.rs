//! Replays `tests/parity/text_utils.json` through the port.

use std::borrow::Cow;

use serde_json::Value;
use trogonai_harness_text::ascii::contains_ignore_case;
use trogonai_harness_text::boundary::{normalize_line_endings, prefix_by_bytes};
use trogonai_harness_text::terminal::{TerminalSafe, is_terminal_safe, visible_width_when_escaped};
use trogonai_harness_text::{
    DisplayUrl, ModelScalar, ModelText, StreamingEstimator, clipped_label, is_model_safe, mask_secrets,
    sanitize_assistant_text,
};
use trogonai_harness_types::TokenCount;

const FIXTURE: &str = include_str!("parity/text_utils.json");

struct Case<'a> {
    index: usize,
    value: &'a Value,
}

impl Case<'_> {
    fn function(&self) -> &str {
        self.str_field("function")
    }

    fn str_field(&self, name: &str) -> &str {
        self.value
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("case {} lacks string field {name}", self.index))
    }

    fn limit(&self) -> usize {
        let raw = self
            .value
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| panic!("case {} lacks `limit`", self.index));
        usize::try_from(raw).expect("limit fits usize")
    }

    fn bytes(&self) -> Vec<u8> {
        let hex = self.str_field("input_hex");
        assert!(hex.len().is_multiple_of(2), "case {}: odd hex length", self.index);
        (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex digit"))
            .collect()
    }

    fn expect_str(&self, actual: &str) {
        let expected = self.str_field("output");
        assert_eq!(
            actual,
            expected,
            "case {} ({}): {}",
            self.index,
            self.function(),
            self.value
        );
    }

    fn expect_bool(&self, actual: bool) {
        let expected = self
            .value
            .get("output_bool")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| panic!("case {} lacks `output_bool`", self.index));
        assert_eq!(actual, expected, "case {} ({})", self.index, self.function());
    }

    fn expect_count(&self, actual: u64) {
        let expected = self
            .value
            .get("output_count")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| panic!("case {} lacks `output_count`", self.index));
        assert_eq!(actual, expected, "case {} ({})", self.index, self.function());
    }
}

fn cases() -> (Value, usize) {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture parses");
    let count = fixture
        .get("cases")
        .and_then(Value::as_array)
        .map(Vec::len)
        .expect("fixture has cases");
    (fixture, count)
}

#[test]
fn the_fixture_records_its_source_commit() {
    let (fixture, count) = cases();
    let commit = fixture["source_commit"].as_str().expect("source_commit");
    assert_eq!(commit.len(), 40, "source_commit is a full sha");
    assert!(commit.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(fixture["unit"], "text_utils");
    assert!(count > 100, "the driver produced {count} cases");
}

#[test]
fn every_case_matches_the_conformance_fixture() {
    let (fixture, _) = cases();
    let mut seen = 0usize;
    for (index, value) in fixture["cases"].as_array().unwrap().iter().enumerate() {
        let case = Case { index, value };
        replay(&case);
        seen += 1;
    }
    assert!(seen > 0);
}

fn replay(case: &Case<'_>) {
    match case.function() {
        "maskSecrets" => case.expect_str(mask_secrets(case.str_field("input")).as_str()),
        "sanitizeAssistantText" => {
            case.expect_str(sanitize_assistant_text(case.str_field("input")));
        }
        "redactUrlForDisplay" => {
            case.expect_str(DisplayUrl::redacted(case.str_field("input")).as_str());
        }
        "encodeTerminalSafe" => {
            let encoded = TerminalSafe::encode(&case.bytes(), case.limit());
            case.expect_str(encoded.as_str());
            let truncated = case.value["truncated"].as_bool().expect("truncated");
            assert_eq!(
                encoded.was_truncated(),
                truncated,
                "case {}: truncation flag",
                case.index
            );
        }
        "isTerminalSafe" => case.expect_bool(is_terminal_safe(&case.bytes())),
        "terminalSafeVisibleWidth" => {
            case.expect_count(visible_width_when_escaped(&case.bytes()) as u64);
        }
        "isModelSafeText" => case.expect_bool(is_model_safe(&case.bytes())),
        "sanitizeModelText" => {
            let bytes = case.bytes();
            case.expect_str(ModelText::from_bytes(&bytes).as_str());
        }
        "clippedLabel" => {
            let label: Cow<'_, str> = clipped_label(case.str_field("input"), case.limit());
            case.expect_str(&label);
        }
        "utf8PrefixByBytes" => {
            case.expect_str(prefix_by_bytes(case.str_field("input"), case.limit()));
        }
        "normalizeLineEndingsInPlace" => {
            case.expect_str(&normalize_line_endings(case.str_field("input")));
        }
        "containsIgnoreCase" => {
            case.expect_bool(contains_ignore_case(case.str_field("input"), case.str_field("needle")))
        }
        "StreamingEstimator" => {
            let mut estimator = StreamingEstimator::new();
            for chunk in case.value["chunks"].as_array().expect("chunks") {
                estimator.consume(chunk.as_str().expect("chunk is text"));
            }
            let TokenCount::Estimated(tokens) = estimator.estimate() else {
                panic!("case {}: estimator reports an estimate", case.index);
            };
            case.expect_count(tokens);
        }
        "scalarAlloc" => case.expect_str(ModelScalar::encode(case.str_field("input")).as_str()),
        other => panic!(
            "case {}: no Rust counterpart mapped for `{other}`; add one here",
            case.index
        ),
    }
}
