use serde_json::json;

use crate::google::{rpc, r#type::DateTime};
use crate::test_support::assert_diagnostic;
use crate::trogon::error::v1alpha1::{FieldOptions, MessageOptions};
use crate::trogon::nats::micro::v1alpha1 as micro;
use crate::trogonai::grpc_nats_micro::v1 as echo;

#[test]
fn error_annotations_expose_identity_and_selected_policy_in_diagnostics() {
    assert_diagnostic::<MessageOptions>(
        json!({"template": {
            "domain": "scheduler.example", "reason": "CAPACITY", "message": "No slots",
            "code": "RESOURCE_EXHAUSTED", "visibility": "VISIBILITY_PUBLIC",
            "helpLinks": [{"url": "https://example.com/help", "description": "Limits"}],
            "metadata": [{"key": "limit", "value": "jobs", "visibility": "VISIBILITY_PRIVATE"}]
        }}),
        &[
            "MessageOptions",
            "Template",
            "domain: \"scheduler.example\"",
            "reason: \"CAPACITY\"",
            "message: \"No slots\"",
            "RESOURCE_EXHAUSTED",
            "VISIBILITY_PUBLIC",
            "HelpLink",
            "url: \"https://example.com/help\"",
            "description: \"Limits\"",
            "MetadataEntry",
            "key: \"limit\"",
            "value: \"jobs\"",
            "VISIBILITY_PRIVATE",
        ],
    );
    for (input, policy) in [
        (json!({"defaultValue": "fallback"}), "DefaultValue(\"fallback\")"),
        (json!({"value": "fixed"}), "Value(\"fixed\")"),
    ] {
        assert_diagnostic::<FieldOptions>(input, &["FieldOptions", policy]);
    }
    assert_diagnostic::<crate::r#gen::elixirpb::FileOptions>(
        json!({"modulePrefix": "Example"}),
        &["FileOptions", "module_prefix: Some(\"Example\")"],
    );
}

#[test]
fn rpc_diagnostics_retain_detail_identity_and_nested_payload_values() {
    assert_diagnostic::<rpc::ErrorInfo>(
        json!({"reason": "QUOTA", "domain": "scheduler.example", "metadata": {"limit": "100"}}),
        &[
            "ErrorInfo",
            "reason: \"QUOTA\"",
            "domain: \"scheduler.example\"",
            "\"limit\": \"100\"",
        ],
    );
    assert_diagnostic::<rpc::RetryInfo>(
        json!({"retryDelay": "1.000000002s"}),
        &["RetryInfo", "seconds: 1", "nanos: 2"],
    );
    assert_diagnostic::<rpc::DebugInfo>(
        json!({"stackEntries": ["schedule", "deliver"], "detail": "timeout"}),
        &[
            "DebugInfo",
            "stack_entries: [\"schedule\", \"deliver\"]",
            "detail: \"timeout\"",
        ],
    );
    assert_diagnostic::<rpc::QuotaFailure>(
        json!({"violations": [{"subject": "jobs", "description": "limit", "apiService": "scheduler",
            "quotaMetric": "deliveries", "quotaId": "daily", "quotaDimensions": {"region": "west"},
            "quotaValue": "100", "futureQuotaValue": "200"}]}),
        &[
            "QuotaFailure",
            "Violation",
            "subject: \"jobs\"",
            "description: \"limit\"",
            "api_service: \"scheduler\"",
            "quota_metric: \"deliveries\"",
            "quota_id: \"daily\"",
            "\"region\": \"west\"",
            "quota_value: 100",
            "future_quota_value: Some(200)",
        ],
    );
    assert_diagnostic::<rpc::PreconditionFailure>(
        json!({"violations": [{"type": "VERSION", "subject": "backup", "description": "changed"}]}),
        &[
            "PreconditionFailure",
            "Violation",
            "type: \"VERSION\"",
            "subject: \"backup\"",
            "description: \"changed\"",
        ],
    );
    assert_diagnostic::<rpc::BadRequest>(
        json!({"fieldViolations": [{"field": "cron", "description": "invalid", "reason": "SYNTAX",
            "localizedMessage": {"locale": "es", "message": "Inválido"}}]}),
        &[
            "BadRequest",
            "FieldViolation",
            "field: \"cron\"",
            "description: \"invalid\"",
            "reason: \"SYNTAX\"",
            "LocalizedMessage",
            "locale: \"es\"",
            "message: \"Inválido\"",
        ],
    );
    assert_diagnostic::<rpc::RequestInfo>(
        json!({"requestId": "request-7", "servingData": "west"}),
        &["RequestInfo", "request_id: \"request-7\"", "serving_data: \"west\""],
    );
    assert_diagnostic::<rpc::ResourceInfo>(
        json!({"resourceType": "schedule", "resourceName": "backup", "owner": "project", "description": "removed"}),
        &[
            "ResourceInfo",
            "resource_type: \"schedule\"",
            "resource_name: \"backup\"",
            "owner: \"project\"",
            "description: \"removed\"",
        ],
    );
    assert_diagnostic::<rpc::Help>(
        json!({"links": [{"description": "Limits", "url": "https://example.com/help"}]}),
        &[
            "Help",
            "Link",
            "description: \"Limits\"",
            "url: \"https://example.com/help\"",
        ],
    );
    assert_diagnostic::<rpc::Status>(
        json!({"code": 5, "message": "missing"}),
        &["Status", "code: 5", "message: \"missing\"", "details: []"],
    );
}

#[test]
fn civil_datetime_diagnostics_distinguish_zone_rules_from_fixed_offsets() {
    for (offset, fragments) in [
        (json!({"utcOffset": "3600s"}), vec!["UtcOffset", "seconds: 3600"]),
        (
            json!({"timeZone": {"id": "Europe/Paris", "version": "2025b"}}),
            vec!["TimeZone", "id: \"Europe/Paris\"", "version: \"2025b\""],
        ),
    ] {
        let mut input =
            json!({"year": 2026, "month": 9, "day": 5, "hours": 11, "minutes": 12, "seconds": 13, "nanos": 123});
        input
            .as_object_mut()
            .expect("datetime")
            .extend(offset.as_object().expect("offset").clone());
        assert_diagnostic::<DateTime>(
            input.clone(),
            &[
                "DateTime",
                "year: 2026",
                "month: 9",
                "day: 5",
                "hours: 11",
                "minutes: 12",
                "seconds: 13",
                "nanos: 123",
            ],
        );
        assert_diagnostic::<DateTime>(input, &fragments);
    }
}

#[test]
fn transport_diagnostics_retain_response_identity_and_discovery_metadata() {
    assert_diagnostic::<echo::SayRequest>(json!({"message": "hello"}), &["SayRequest", "message: Some(\"hello\")"]);
    assert_diagnostic::<echo::SayResponse>(
        json!({"message": "hello"}),
        &["SayResponse", "message: Some(\"hello\")"],
    );
    assert_diagnostic::<echo::FailRequest>(
        json!({"code": "UNAVAILABLE", "message": "retry"}),
        &["FailRequest", "UNAVAILABLE", "message: Some(\"retry\")"],
    );
    assert_diagnostic::<echo::FailResponse>(
        json!({"message": "failed"}),
        &["FailResponse", "message: Some(\"failed\")"],
    );
    assert_diagnostic::<micro::ServiceOptions>(
        json!({"version": "1.2.3", "description": "Delivery",
        "metadata": {"region": "west"}, "contentType": "CONTENT_TYPE_PROTOBUF"}),
        &[
            "ServiceOptions",
            "version: Some(\"1.2.3\")",
            "description: Some(\"Delivery\")",
            "\"region\": \"west\"",
            "CONTENT_TYPE_PROTOBUF",
        ],
    );
    assert_diagnostic::<micro::MethodOptions>(
        json!({"metadata": {"region": "west"}}),
        &["MethodOptions", "\"region\": \"west\""],
    );
}
