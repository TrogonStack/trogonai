use std::collections::BTreeSet;
use std::convert::Infallible;

use http_body_util::{BodyExt, Full};
use prost::Message;
use prost::bytes::Bytes;
use tonic::codegen::http;
use tower::service_fn;

use super::*;

#[tokio::test]
async fn every_release_method_reaches_its_grpc_path_with_its_stream_cardinality() -> Result<()> {
    let expected = api::METHODS
        .iter()
        .flat_map(|(service, methods)| methods.iter().map(move |rpc| format!("{service}.{rpc}")))
        .collect::<BTreeSet<_>>();
    let inventory = methods();
    assert_eq!(api::METHODS.len(), 21);
    assert_eq!(expected.len(), 151);
    assert_eq!(
        inventory
            .iter()
            .map(|m| m.full_name().to_owned())
            .collect::<BTreeSet<_>>(),
        expected
    );
    for rpc in inventory {
        assert_eq!(method(&name(&rpc))?, rpc);
        let schema = describe(&rpc);
        assert!(schema["definitions"][rpc.input().full_name()].is_object());
        assert!(schema["definitions"][rpc.output().full_name()].is_object());
        let path = format!("/{}/{}", rpc.parent_service().full_name(), rpc.name());
        let requests = if rpc.is_client_streaming() { 2 } else { 1 };
        let replies = if rpc.is_server_streaming() { 2 } else { 1 };
        let route = service_fn(move |request: http::Request<Body>| {
            assert_eq!(request.uri().path(), path);
            assert!(request.headers().contains_key("grpc-timeout"));
            assert!(
                request
                    .headers()
                    .get(api::proof::METADATA)
                    .is_some_and(|v| v.is_sensitive())
            );
            async move {
                let bytes = request.into_body().collect().await?.to_bytes();
                assert_eq!(bytes.as_ref(), vec![0; 5 * requests]);
                // A gRPC frame containing an empty protobuf message has a five-byte header.
                let mut trailers = http::HeaderMap::new();
                trailers.insert("grpc-status", http::HeaderValue::from_static("0"));
                let frames = Full::new(Bytes::from(vec![0; 5 * replies]));
                let body = Body::new(frames.with_trailers(async { Some(Ok(trailers)) }));
                http::Response::builder()
                    .header("content-type", "application/grpc")
                    .body(body)
                    .map_err(|_| tonic::Status::internal("response"))
            }
        });
        let mut auth = AsciiMetadataValue::from_static("fixture");
        auth.set_sensitive(true);
        let frames = tokio_stream::iter(vec![parse(&rpc, b"{}")?; requests]);
        let mut response = invoke(route, &rpc, frames, Some(&auth), Duration::from_secs(1)).await?;
        for _ in 0..replies {
            let message = response
                .message()
                .await?
                .ok_or_else(|| anyhow::anyhow!("missing reply"))?;
            assert_eq!(message, DynamicMessage::new(rpc.output()));
        }
        assert!(response.message().await?.is_none());
    }
    Ok(())
}

#[test]
fn request_fields_survive_typed_decoding_and_unknown_values_stay_private() -> Result<()> {
    let rpc = method("Machine.Create")?;
    let input = parse(&rpc, br#"{"on":"worker-a","described":{"name":"test"}}"#)?;
    let typed = api::machine::CreateRequest::decode(input.encode_to_vec().as_slice())?;
    assert_eq!(typed.on.as_deref(), Some("worker-a"));
    assert_eq!(typed.described.and_then(|d| d.name).as_deref(), Some("test"));
    for invalid in [br#"{"unknown":"private"}"#.as_slice(), br#"{} {"unknown":"private"}"#] {
        let Err(error) = parse(&rpc, invalid) else {
            anyhow::bail!("accepted invalid input")
        };
        assert!(!error.to_string().contains("private"));
    }
    assert!(method("Machine.Unknown").is_err());
    assert!(method("Machine.Get/Other").is_err());
    Ok(())
}

#[tokio::test]
async fn anonymous_control_calls_do_not_forward_authorization_or_server_error_text() -> Result<()> {
    let rpc = method("Access.Provider")?;
    let route = service_fn(|request: http::Request<Body>| async move {
        assert!(!request.headers().contains_key(api::proof::METADATA));
        Ok::<_, Infallible>(tonic::Status::permission_denied("private").into_http())
    });
    let messages = tokio_stream::once(parse(&rpc, b"{}")?);
    let Err(error) = invoke(route, &rpc, messages, None, Duration::from_secs(1)).await else {
        anyhow::bail!("accepted denied call");
    };
    assert!(!error.to_string().contains("private"));
    for api in [
        "http://example.com",
        "https://user@localhost",
        "https://example.com/other",
    ] {
        assert!(Control::connect(api, None).await.is_err());
    }
    Ok(())
}
