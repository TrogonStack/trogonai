use super::GenerateContentEndpointError::{HostLocationMismatch, Shape};
use super::*;
use crate::provider_connection::google;

const REGIONAL: &str =
    "https://us-central1-aiplatform.googleapis.com/v1/projects/acme-models/locations/us-central1/publishers/google";
const GLOBAL: &str = "https://aiplatform.googleapis.com/v1/projects/acme-models/locations/global/publishers/google";

#[test]
fn derives_the_regional_and_global_endpoints_from_project_and_location() {
    let model = ModelId::parse("gemini-2.5-flash").unwrap();
    for (location, base_url) in [("us-central1", REGIONAL), ("global", GLOBAL)] {
        let endpoint = GenerateContentEndpoint::new(
            ProjectId::parse("acme-models").unwrap(),
            Location::parse(location).unwrap(),
        );
        assert_eq!(endpoint.base_url(), base_url);
        assert_eq!(GenerateContentEndpoint::parse(base_url), Ok(endpoint.clone()));
        assert!(!endpoint.is_reviewed());
        assert_eq!(
            endpoint.uri(&model).unwrap().to_string(),
            format!("{base_url}/models/gemini-2.5-flash:generateContent")
        );
    }
    for region in ["europe-west4", "northamerica-northeast2", "me-central2"] {
        assert!(Location::parse(region).is_ok(), "{region}");
    }
}

#[test]
fn admits_only_the_reviewed_staging_generate_content_route() {
    let uri = generate_content_uri(BASE_URL, MODEL).unwrap();
    assert_eq!(uri.to_string(), format!("{BASE_URL}/models/{MODEL}:generateContent"));
    let reviewed = GenerateContentEndpoint::parse(BASE_URL).unwrap();
    assert!(reviewed.is_reviewed());
    for (base_url, model) in [
        (REGIONAL, MODEL),
        (GLOBAL, MODEL),
        (BASE_URL, "gemini-2.5-pro"),
        (BASE_URL, "gemini-2.5-flash:rawPredict"),
    ] {
        assert!(generate_content_uri(base_url, model).is_none(), "{base_url} {model}");
    }
}

#[test]
fn refuses_any_other_base_url_form() {
    let other_host = |host: &str, location: &str| {
        format!("https://{host}/v1/projects/acme-models/locations/{location}/publishers/google")
    };
    for base_url in [
        google::BASE_URL.to_owned(),
        "https://aiplatform.googleapis.com/v1/publishers/google".to_owned(),
        REGIONAL.replacen("https://", "http://", 1),
        format!("{REGIONAL}/"),
        format!("{REGIONAL}?key=secret"),
        format!("{REGIONAL}#fragment"),
        format!("{REGIONAL}/models/gemini-2.5-flash"),
        REGIONAL.replace("/v1/", "/v1beta1/"),
        REGIONAL.replace("publishers/google", "publishers/anthropic"),
    ] {
        assert_eq!(GenerateContentEndpoint::parse(&base_url), Err(Shape), "{base_url}");
    }
    for base_url in [
        other_host("aiplatform.googleapis.com", "us-central1"),
        other_host("us-central1-aiplatform.googleapis.com", "global"),
        other_host("us-central1-aiplatform.googleapis.com", "europe-west4"),
        other_host("generativelanguage.googleapis.com", "global"),
        other_host("user@aiplatform.googleapis.com", "global"),
        other_host("aiplatform.googleapis.com:443", "global"),
        other_host("aiplatform.googleapis.com.example.net", "global"),
        other_host("AIPLATFORM.googleapis.com", "global"),
    ] {
        assert_eq!(
            GenerateContentEndpoint::parse(&base_url),
            Err(HostLocationMismatch),
            "{base_url}"
        );
    }
}

#[test]
fn refuses_unreviewable_projects_locations_and_models() {
    for project in [
        "short",
        "1cme-models",
        "acme-models-",
        "Acme-models",
        "example.com:acme-models",
        "123456789012",
        "acme%2Fmodels",
        "..",
        "a234567890123456789012345678901",
    ] {
        assert_eq!(ProjectId::parse(project), Err(ProjectIdError), "{project}");
        assert!(
            GenerateContentEndpoint::parse(&REGIONAL.replace("acme-models", project)).is_err(),
            "{project}"
        );
    }
    for location in [
        "",
        "us",
        "eu",
        "us-central",
        "us-central1-a",
        "-central1",
        "us-1",
        "US-central1",
        "us.central1",
        "evil.example.com/us-central1",
    ] {
        assert_eq!(Location::parse(location), Err(LocationError), "{location}");
    }
    for model in [
        "claude-sonnet-4@20250514",
        "gemini-flash-latest",
        "gemini-2.5-flash:rawPredict",
        "gemini-2.5-flash/../other",
        "gemini-",
        "",
    ] {
        assert_eq!(ModelId::parse(model), Err(ModelIdError), "{model}");
    }
}

#[test]
fn validates_the_finite_vertex_request_and_response_contract() {
    let request = request_body("hello", PRIMARY_MAX_OUTPUT_TOKENS).unwrap();
    assert!(validate_request(&request));
    let response = serde_json::json!({
        "modelVersion": "gemini-2.5-flash-001",
        "candidates": [{"content": {"role": "model", "parts": [{"text": "OK"}]}, "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1, "thoughtsTokenCount": 2}
    });
    let reply = decode_response(&serde_json::to_vec(&response).unwrap(), MODEL, 3).unwrap();
    assert_eq!(reply.text, "OK");
    assert_eq!(reply.input_tokens, 3);
    assert_eq!(reply.output_tokens, 3);

    for invalid in [
        serde_json::json!({"candidates": [], "usageMetadata": {}, "modelVersion": MODEL}),
        serde_json::json!({
            "modelVersion": "gemini-2.5-pro",
            "candidates": [{"content": {"role": "model", "parts": [{"text": "OK"}]}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1}
        }),
        serde_json::json!({
            "modelVersion": "gemini-2.5-flash-lite",
            "candidates": [{"content": {"role": "model", "parts": [{"text": "OK"}]}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1}
        }),
        serde_json::json!({
            "modelVersion": MODEL,
            "candidates": [{"content": {"role": "model", "parts": [{"text": "OK"}]}, "finishReason": "MAX_TOKENS"}],
            "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1}
        }),
    ] {
        assert!(decode_response(&serde_json::to_vec(&invalid).unwrap(), MODEL, PRIMARY_MAX_OUTPUT_TOKENS).is_none());
    }
}

#[test]
fn the_public_gemini_driver_does_not_serve_a_vertex_endpoint() {
    for base_url in [REGIONAL, GLOBAL] {
        assert!(google::generate_content_uri(base_url, "gemini-2.5-flash").is_none());
        assert!(google::stream_generate_content_uri(base_url, "gemini-2.5-flash").is_none());
    }
}
