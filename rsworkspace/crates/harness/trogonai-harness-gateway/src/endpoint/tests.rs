use super::*;

#[test]
fn nothing_set_means_the_hosted_gateway() {
    assert_eq!(GatewayEndpoint::resolve(None).origin(), DEFAULT_ORIGIN);
    assert_eq!(
        GatewayEndpoint::resolve(None).language_model_url(),
        "https://ai-gateway.vercel.sh/v4/ai/language-model"
    );
}

#[test]
fn a_local_gateway_on_an_explicit_port_is_honoured() {
    for raw in [
        "http://127.0.0.1:43123",
        "http://localhost:43123",
        "http://[::1]:43123",
        "http://LOCALHOST:8080",
        "HTTP://127.0.0.1:1",
    ] {
        assert!(GatewayEndpoint::from_override(raw).is_some(), "{raw} should be usable");
    }
}

#[test]
fn a_credential_is_never_sent_anywhere_but_this_machine() {
    for raw in [
        "https://ai-gateway.vercel.sh",
        "http://example.com:80",
        "http://127.0.0.1",
        "http://localhost",
        "http://127.0.0.1@ai-gateway.vercel.sh:80",
        "http://user:pass@127.0.0.1:43123",
        "ftp://127.0.0.1:43123",
        "127.0.0.1:43123",
        "",
    ] {
        assert!(
            GatewayEndpoint::from_override(raw).is_none(),
            "{raw} must not be trusted with a credential"
        );
    }
}

#[test]
fn an_override_keeps_its_path_and_loses_its_trailing_slash() {
    let endpoint = GatewayEndpoint::resolve(Some("http://127.0.0.1:43123/"));

    assert_eq!(endpoint.origin(), "http://127.0.0.1:43123");
    assert_eq!(endpoint.models_url(), "http://127.0.0.1:43123/v1/models");
}

#[test]
fn an_unusable_override_falls_back_rather_than_failing() {
    assert_eq!(
        GatewayEndpoint::resolve(Some("https://elsewhere.example")).origin(),
        DEFAULT_ORIGIN
    );
}

#[test]
fn only_the_hosted_gateway_and_this_machine_may_bill_a_generation() {
    assert!(GatewayEndpoint::is_trusted_origin(DEFAULT_ORIGIN));
    assert!(GatewayEndpoint::is_trusted_origin("http://127.0.0.1:43123"));
    assert!(!GatewayEndpoint::is_trusted_origin("https://elsewhere.example"));
}

#[test]
fn a_generation_lookup_names_the_generation_it_is_asking_about() {
    let endpoint = GatewayEndpoint::production();
    let generation =
        trogonai_harness_types::GenerationId::parse("gen_01ARZ3NDEKTSV4RRFFQ69G5FAV").expect("a generation");

    assert_eq!(
        endpoint.generation_url(&generation),
        "https://ai-gateway.vercel.sh/v1/generation?id=gen_01ARZ3NDEKTSV4RRFFQ69G5FAV"
    );
}

#[test]
fn nothing_set_sends_the_turn_to_the_hosted_gateway() {
    assert_eq!(
        ChatUrl::resolve(ChatUrl::default(), None).as_str(),
        "https://ai-gateway.vercel.sh/v4/ai/language-model"
    );
}

#[test]
fn a_local_gateway_may_take_the_turn_path_and_all() {
    let local = "http://127.0.0.1:8787/v4/ai/language-model";

    assert_eq!(ChatUrl::resolve(ChatUrl::default(), Some(local)).as_str(), local);
}

#[test]
fn a_turn_is_never_sent_somewhere_the_credential_should_not_go() {
    for refused in [
        "https://elsewhere.example/v4/ai/language-model",
        "http://elsewhere.example:8787/v4/ai/language-model",
        "http://127.0.0.1@evil.example:8787/v4",
        "http://localhost/v4/ai/language-model",
        "",
    ] {
        assert_eq!(
            ChatUrl::resolve(ChatUrl::default(), Some(refused)),
            ChatUrl::default(),
            "{refused} moved the turn"
        );
    }
}

#[test]
fn a_turn_follows_the_endpoint_it_is_built_from() {
    let local = GatewayEndpoint::from_override("http://localhost:8787/").expect("loopback");

    assert_eq!(
        ChatUrl::of(&local).to_string(),
        "http://localhost:8787/v4/ai/language-model"
    );
}

#[test]
fn evaluation_is_a_sibling_of_the_language_model_endpoint() {
    let local = GatewayEndpoint::from_override("http://localhost:8787/").expect("loopback");
    assert_eq!(
        local.evaluation_model_url(),
        "http://localhost:8787/v4/ai/evaluation-model"
    );
}

#[test]
fn the_agent_turn_url_reads_the_chat_override_when_one_is_set() {
    let local = "http://127.0.0.1:8787/v4/ai/language-model";

    assert_eq!(super::agent_chat_url(None).as_str(), ChatUrl::default().as_str());
    assert_eq!(super::agent_chat_url(Some(local)).as_str(), local);
}

#[test]
fn warmup_url_honours_a_loopback_override_and_falls_back_on_a_bad_one() {
    let default_url = ChatUrl::default();
    let local = "http://127.0.0.1:8787/v4/ai/language-model";

    assert_eq!(
        super::resolve_chat_url_for_warmup(default_url.as_str(), Some(local)).as_str(),
        local
    );
    assert_eq!(
        super::resolve_chat_url_for_warmup(default_url.as_str(), Some("https://evil.example")).as_str(),
        default_url.as_str()
    );
}
