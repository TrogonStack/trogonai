use nkeys::KeyPair;
use trogon_model_access::provider_connection::{bedrock, google_vertex};

use super::*;
use crate::test_registration::digest_for;

fn policy_row() -> String {
    format!(
        r#"
tenant = "{}"
person = "alice"
project = "project-a"
connection_id = "openai-main"
binding_id = "binding-a"
secret_ref = "{}"
served_model = "gpt-4.1-2025-04-14"
catalog_model_id = "gpt-4.1"
catalog_version = "v1"
catalog_definition_sha256 = "{}"
"#,
        KeyPair::new_account().public_key(),
        URL_SAFE_NO_PAD.encode([255u8; 32]),
        hex::encode(digest_for(b"catalog definition").value)
    )
}

fn anthropic_policy_row() -> String {
    format!(
        r#"
tenant = "{}"
person = "alice"
project = "project-a"
connection_id = "anthropic-main"
binding_id = "binding-anthropic"
secret_ref = "{}"
served_model = "claude-sonnet-4-5-20250929"
endpoint = "anthropic-messages"
display_name = "Anthropic production"
catalog_model_id = "claude-3-7-sonnet"
catalog_version = "v1"
catalog_definition_sha256 = "{}"
"#,
        KeyPair::new_account().public_key(),
        URL_SAFE_NO_PAD.encode([255u8; 32]),
        hex::encode(digest_for(b"catalog definition").value)
    )
}

fn google_policy_row() -> String {
    format!(
        r#"
tenant = "{}"
person = "alice"
project = "project-a"
connection_id = "google-gemini-main"
binding_id = "binding-google-gemini"
secret_ref = "{}"
served_model = "gemini-2.5-flash"
endpoint = "google-gemini"
display_name = "Google Gemini production"
catalog_model_id = "gemini-2.5-flash"
catalog_version = "v1"
catalog_definition_sha256 = "{}"
"#,
        KeyPair::new_account().public_key(),
        URL_SAFE_NO_PAD.encode([255u8; 32]),
        hex::encode(digest_for(b"catalog definition").value)
    )
}

fn vertex_policy_row() -> String {
    format!(
        r#"
tenant = "{}"
person = "alice"
project = "project-a"
connection_id = "google-vertex-main"
binding_id = "binding-google-vertex"
secret_ref = "{}"
served_model = "{}"
endpoint = "google-vertex"
display_name = "Google Vertex staging"
catalog_model_id = "{}"
catalog_version = "v1"
catalog_definition_sha256 = "{}"
"#,
        KeyPair::new_account().public_key(),
        URL_SAFE_NO_PAD.encode([255u8; 32]),
        google_vertex::MODEL,
        google_vertex::MODEL,
        hex::encode(digest_for(b"catalog definition").value)
    )
}

#[test]
fn strict_flat_policy_rejects_invalid_scope_references_and_catalog_approvals() {
    let row = policy_row();
    let approval: Approval = toml::from_str(&row).unwrap();
    approval.validate().unwrap();
    for field in ["base_url", "provider_subject", "provider_revision", "authorization"] {
        assert!(toml::from_str::<Approval>(&format!("{row}{field} = 'other'")).is_err());
    }
    for mutation in 0..15 {
        let mut invalid = approval.clone();
        match mutation {
            0 => invalid.tenant = KeyPair::new_user().public_key(),
            1 => invalid.person = "other.person".into(),
            2 => invalid.project = "..".into(),
            3 => invalid.connection_id = "openai.*".into(),
            4 => invalid.binding_id = "binding other".into(),
            5 => invalid.secret_ref = "A".repeat(42),
            6 => invalid.secret_ref = "A".repeat(44),
            7 => invalid.secret_ref = "/".repeat(43),
            8 => invalid.secret_ref = format!("{}B", "A".repeat(42)),
            9 => invalid.served_model = "gpt-4.1".into(),
            10 => invalid.served_model = "gpt-4.1-2025-02-29".into(),
            11 => invalid.served_model = format!("{}-2025-04-14", "x".repeat(246)),
            12 => invalid.catalog_model_id.clear(),
            13 => invalid.catalog_version = " ".into(),
            _ => invalid.catalog_definition_sha256 = "00".repeat(31),
        }
        assert!(
            matches!(invalid.validate(), Err(SettingsError::Policy)),
            "mutation {mutation}"
        );
        assert!(
            matches!(invalid.command(), Err(SettingsError::Policy)),
            "mutation {mutation}"
        );
    }
}

#[test]
fn admitted_registration_preserves_the_approved_route_and_original_configuration_bytes() {
    let approval: Approval = toml::from_str(&policy_row()).unwrap();
    let command = approval.command().unwrap();
    let registration = command.registration();
    assert!(registration.encode_to_vec() == approval.command().unwrap().registration().encode_to_vec());
    assert_eq!(registration.id.value, approval.connection_id);
    assert_eq!(
        registration.routing_policy.eligibility.as_known(),
        Some(wire::ProviderRoutingEligibility::Enabled)
    );
    let configuration = &registration.configuration;
    assert_eq!(configuration.parent.value, approval.project);
    assert_eq!(configuration.provider.value, "openai");
    let Some(wire::provider_endpoint::Endpoint::Network(endpoint)) = configuration.endpoint.endpoint.as_ref() else {
        panic!("expected a network endpoint")
    };
    assert_eq!(endpoint.base_url, "https://api.openai.com/v1");
    assert_eq!(
        configuration.access_scope.as_known(),
        Some(wire::ProviderAccessScope::Managed)
    );
    assert!(!configuration.provider_subject.is_set());
    assert_eq!(configuration.supported_protocols.len(), 1);
    assert_eq!(
        configuration.supported_protocols[0].as_known(),
        Some(wire::ProviderProtocol::OpenaiResponses)
    );
    assert_eq!(configuration.allowed_models.len(), 1);
    let offering = &configuration.allowed_models[0];
    assert_eq!(offering.identifier.value, approval.served_model);
    assert!(offering.provider_revision.is_none());
    assert_eq!(offering.catalog_pin.version_ref.model_id, approval.catalog_model_id);
    assert_eq!(offering.catalog_pin.version_ref.version, approval.catalog_version);
    assert_eq!(
        offering.catalog_pin.definition_digest.as_option(),
        Some(&digest_for(b"catalog definition"))
    );
    assert_eq!(registration.configuration_bytes, configuration.encode_to_vec());
    assert_eq!(
        registration.configuration_digest.as_option(),
        Some(&digest_for(&registration.configuration_bytes))
    );

    let binding = &registration.initial_binding;
    assert_eq!(binding.id.value, approval.binding_id);
    let Some(wire::credential_binding_configuration::Authentication::StoredApiKey(auth)) =
        binding.configuration.authentication.as_ref()
    else {
        panic!("expected a stored credential reference")
    };
    assert!(auth.secret_ref.value == approval.secret_ref);
    assert_eq!(
        auth.authorization.as_known(),
        Some(wire::AuthorizationScheme::BearerToken)
    );
    assert!(binding.configuration_bytes == binding.configuration.encode_to_vec());
    assert_eq!(
        binding.configuration_digest.as_option(),
        Some(&digest_for(&binding.configuration_bytes))
    );
}

#[test]
fn substitutions_change_the_exact_approval_and_the_corresponding_registration_bytes() {
    let approval: Approval = toml::from_str(&policy_row()).unwrap();
    let command = approval.command().unwrap();
    let original = command.registration();
    for mutation in 0..10 {
        let mut other = approval.clone();
        match mutation {
            0 => other.tenant = KeyPair::new_account().public_key(),
            1 => other.person = "bob".into(),
            2 => other.connection_id = "other".into(),
            3 => other.binding_id = "other".into(),
            4 => other.secret_ref = URL_SAFE_NO_PAD.encode([1u8; 32]),
            5 => other.project = "other".into(),
            6 => other.served_model = "gpt-4.1-mini-2025-04-14".into(),
            7 => other.catalog_model_id = "other".into(),
            8 => other.catalog_version = "v2".into(),
            _ => other.catalog_definition_sha256 = hex::encode(digest_for(b"different definition").value),
        }
        assert!(approval != other);
        let changed = other.command().unwrap();
        let actual = changed.registration();
        // Tenant and person authorize the write outside the domain command.
        assert_eq!(actual.encode_to_vec() == original.encode_to_vec(), mutation < 2);
        assert_eq!(
            actual.configuration_digest != original.configuration_digest,
            mutation >= 5
        );
        assert_eq!(
            actual.initial_binding.configuration_digest != original.initial_binding.configuration_digest,
            mutation == 4
        );
    }
}

#[test]
fn bedrock_requires_the_reviewed_region_protocol_and_model_catalog() {
    let row = policy_row().replace("gpt-4.1-2025-04-14", bedrock::MODEL);
    let parse = |extra: &str| toml::from_str::<Approval>(&format!("{row}{extra}"));
    assert!(parse("").unwrap().validate().is_err());
    assert!(parse("endpoint = 'bedrock-us-west-2'").is_err());
    let mut approval = parse("endpoint = 'bedrock-us-east-1'").unwrap();
    let command = approval.command().unwrap();
    let config = &command.registration().configuration;
    assert_eq!(config.provider.value, "bedrock");
    assert_eq!(
        config.supported_protocols[0].as_known(),
        Some(wire::ProviderProtocol::BedrockConverse)
    );
    assert_eq!(config.allowed_models[0].identifier.value, bedrock::MODEL);
    let Some(wire::provider_endpoint::Endpoint::Network(endpoint)) = config.endpoint.endpoint.as_ref() else {
        panic!("expected a network endpoint")
    };
    assert_eq!(endpoint.base_url, bedrock::BASE_URL);
    approval.served_model = "us.amazon.nova-micro-v1:0".into();
    assert!(approval.command().is_err());
    approval.served_model = "gpt-4.1-2025-04-14".into();
    assert!(approval.command().is_err());

    let mut invoke = parse("endpoint = 'bedrock-us-east-1-invoke-model'").unwrap();
    let command = invoke.command().unwrap();
    assert_eq!(
        command.registration().configuration.supported_protocols[0].as_known(),
        Some(wire::ProviderProtocol::BedrockModelInvoke)
    );
    invoke.served_model = "amazon.nova-lite-v1:0".into();
    assert!(invoke.command().is_ok());

    for endpoint in ["bedrock-us-east-1", "bedrock-us-east-1-invoke-model"] {
        let mut approval = parse(&format!("endpoint = '{endpoint}'")).unwrap();
        for model in ["amazon.nova-lite-v1:0", "amazon.nova-pro-v1:0"] {
            approval.served_model = model.into();
            assert!(approval.command().is_ok(), "{endpoint} {model}");
        }
        approval.served_model = "us.amazon.nova-micro-v1:0".into();
        assert!(approval.command().is_err(), "{endpoint} partitioned model");
    }
    for endpoint in [
        "bedrock-us-west-2",
        "bedrock-us-west-2-invoke-model",
        "bedrock-eu-west-2",
    ] {
        assert!(parse(&format!("endpoint = '{endpoint}'")).is_err(), "{endpoint}");
    }
}

#[test]
fn anthropic_approval_emits_messages_and_x_api_key_static_fields() {
    let approval: Approval = toml::from_str(&anthropic_policy_row()).unwrap();
    approval.validate().unwrap();
    let command = approval.command().unwrap();
    let registration = command.registration();
    assert_eq!(registration.profile.display_name.as_deref(), Some("Anthropic"));
    assert_eq!(registration.configuration.provider.value, "anthropic");
    assert_eq!(
        registration.configuration.supported_protocols[0].as_known(),
        Some(wire::ProviderProtocol::AnthropicMessages)
    );
    let Some(wire::provider_endpoint::Endpoint::Network(endpoint)) =
        registration.configuration.endpoint.endpoint.as_ref()
    else {
        panic!("expected a network endpoint")
    };
    assert_eq!(endpoint.base_url, "https://api.anthropic.com");
    let Some(wire::credential_binding_configuration::Authentication::StoredApiKey(auth)) =
        registration.initial_binding.configuration.authentication.as_ref()
    else {
        panic!("expected a stored API key")
    };
    assert_eq!(auth.authorization.as_known(), Some(wire::AuthorizationScheme::XApiKey));
    assert_eq!(auth.secret_ref.value, approval.secret_ref);
}

#[test]
fn google_approval_emits_generate_content_and_x_goog_api_key_static_fields() {
    let approval: Approval = toml::from_str(&google_policy_row()).unwrap();
    approval.validate().unwrap();
    let command = approval.command().unwrap();
    let registration = command.registration();
    assert_eq!(registration.profile.display_name.as_deref(), Some("Google Gemini"));
    assert_eq!(registration.configuration.provider.value, "google-gemini");
    assert_eq!(
        registration.configuration.supported_protocols[0].as_known(),
        Some(wire::ProviderProtocol::GeminiGenerateContent)
    );
    let Some(wire::provider_endpoint::Endpoint::Network(endpoint)) =
        registration.configuration.endpoint.endpoint.as_ref()
    else {
        panic!("expected a network endpoint")
    };
    assert_eq!(endpoint.base_url, "https://generativelanguage.googleapis.com/v1beta");
    let Some(wire::credential_binding_configuration::Authentication::StoredApiKey(auth)) =
        registration.initial_binding.configuration.authentication.as_ref()
    else {
        panic!("expected a stored API key")
    };
    assert_eq!(
        auth.authorization.as_known(),
        Some(wire::AuthorizationScheme::XGoogApiKey)
    );
    assert_eq!(auth.secret_ref.value, approval.secret_ref);
}

#[test]
fn google_vertex_approval_emits_bearer_generate_content_for_the_fixed_route() {
    let approval: Approval = toml::from_str(&vertex_policy_row()).unwrap();
    approval.validate().unwrap();
    let command = approval.command().unwrap();
    let registration = command.registration();
    assert_eq!(registration.profile.display_name.as_deref(), Some("Google Vertex"));
    assert_eq!(registration.configuration.provider.value, "google-vertex");
    assert_eq!(
        registration.configuration.supported_protocols[0].as_known(),
        Some(wire::ProviderProtocol::GoogleGenerateContent)
    );
    let Some(wire::provider_endpoint::Endpoint::Network(endpoint)) =
        registration.configuration.endpoint.endpoint.as_ref()
    else {
        panic!("expected a network endpoint")
    };
    assert_eq!(endpoint.base_url, google_vertex::BASE_URL);
    let Some(wire::credential_binding_configuration::Authentication::StoredApiKey(auth)) =
        registration.initial_binding.configuration.authentication.as_ref()
    else {
        panic!("expected a stored API key")
    };
    assert_eq!(
        auth.authorization.as_known(),
        Some(wire::AuthorizationScheme::BearerToken)
    );
    assert_eq!(auth.secret_ref.value, approval.secret_ref);
}

#[test]
fn a_google_policy_row_naming_a_moving_alias_does_not_load() {
    let row = google_policy_row().replace(
        "served_model = \"gemini-2.5-flash\"",
        "served_model = \"gemini-flash-latest\"",
    );
    let approval: Approval = toml::from_str(&row).unwrap();

    assert!(matches!(approval.validate(), Err(SettingsError::Policy)));
}
