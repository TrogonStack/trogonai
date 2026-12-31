use buffa::type_registry::TypeRegistry;
use serde_json::json;

use crate::google::rpc;
use crate::test_support::assert_registered;
use crate::trogon::nats::micro::v1alpha1 as micro;
use crate::trogonai::grpc_nats_micro::v1 as echo;

#[test]
fn rpc_type_urls_dispatch_all_structured_error_detail_codecs() {
    let mut registry = TypeRegistry::new();
    rpc::register_types(&mut registry);
    assert_registered::<rpc::ErrorInfo>(&registry, json!({"reason": "QUOTA", "domain": "scheduler.example"}));
    assert_registered::<rpc::RetryInfo>(&registry, json!({"retryDelay": "1s"}));
    assert_registered::<rpc::DebugInfo>(&registry, json!({"stackEntries": ["deliver"], "detail": "timeout"}));
    assert_registered::<rpc::QuotaFailure>(&registry, json!({"violations": [{"subject": "jobs"}]}));
    assert_registered::<rpc::quota_failure::Violation>(&registry, json!({"subject": "jobs"}));
    assert_registered::<rpc::PreconditionFailure>(&registry, json!({"violations": [{"type": "VERSION"}]}));
    assert_registered::<rpc::precondition_failure::Violation>(&registry, json!({"type": "VERSION"}));
    assert_registered::<rpc::BadRequest>(&registry, json!({"fieldViolations": [{"field": "cron"}]}));
    assert_registered::<rpc::bad_request::FieldViolation>(&registry, json!({"field": "cron"}));
    assert_registered::<rpc::RequestInfo>(&registry, json!({"requestId": "request-7"}));
    assert_registered::<rpc::ResourceInfo>(&registry, json!({"resourceName": "backup"}));
    assert_registered::<rpc::Help>(&registry, json!({"links": [{"url": "https://example.com/help"}]}));
    assert_registered::<rpc::help::Link>(&registry, json!({"url": "https://example.com/help"}));
    assert_registered::<rpc::LocalizedMessage>(&registry, json!({"locale": "es", "message": "Error"}));
    assert_registered::<rpc::Status>(&registry, json!({"code": 5, "message": "missing"}));
}

#[test]
fn registered_transport_types_preserve_discovery_payloads() {
    let mut registry = TypeRegistry::new();
    echo::register_types(&mut registry);
    micro::register_types(&mut registry);
    assert_registered::<echo::SayRequest>(&registry, json!({"message": "hello"}));
    assert_registered::<echo::SayResponse>(&registry, json!({"message": "hello"}));
    assert_registered::<echo::FailRequest>(&registry, json!({"code": "UNAVAILABLE", "message": "retry"}));
    assert_registered::<echo::FailResponse>(&registry, json!({"message": "failed"}));
    assert_registered::<micro::ServiceOptions>(&registry, json!({"version": "1.2.3"}));
    assert_registered::<micro::MethodOptions>(&registry, json!({"metadata": {"region": "west"}}));
}

#[test]
fn registered_content_type_preserves_payloads() {
    let mut registry = TypeRegistry::new();
    crate::trogon::content::v1alpha1::register_types(&mut registry);
    assert_registered::<crate::trogon::content::v1alpha1::Content>(
        &registry,
        json!({"contentType": "text/plain", "data": "aGk="}),
    );
}
