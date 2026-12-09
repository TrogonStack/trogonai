use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{InstaboxApi, InstaboxApiError};
use crate::{InstaboxApiKey, InstaboxEndpoint, MachineId};

#[tokio::test]
async fn bounded_downloads_accept_the_limit_and_reject_larger_bodies() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    for chunked in [false, true] {
        let route = if chunked { "/chunked" } else { "/fixed" };
        let response = ResponseTemplate::new(200).set_body_bytes(b"hello");
        let response = if chunked {
            response.insert_header("transfer-encoding", "chunked")
        } else {
            response
        };
        Mock::given(path(route)).respond_with(response).mount(&server).await;

        let url = format!("{}{route}", server.uri());
        let exact = reqwest::get(&url).await?;
        assert_eq!(exact.content_length(), if chunked { None } else { Some(5) });
        assert_eq!(InstaboxApi::read_bounded(exact, 5).await?, b"hello");
        let oversized = reqwest::get(&url).await?;
        assert!(matches!(
            InstaboxApi::read_bounded(oversized, 4).await,
            Err(InstaboxApiError::ResponseTooLarge { max_bytes: 4 })
        ));
    }
    Ok(())
}

#[tokio::test]
async fn accepted_delete_without_an_operation_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/v1/machines/m_test"))
        .respond_with(ResponseTemplate::new(202))
        .mount(&server)
        .await;
    let api = InstaboxApi::new(InstaboxEndpoint::parse(&server.uri())?, InstaboxApiKey::new("test")?)?;
    let result = api.delete(&MachineId::new("m_test")?, "test-delete").await;
    assert!(matches!(result, Err(InstaboxApiError::Decode(_))), "{result:?}");
    assert!(api.delete(&MachineId::new("missing")?, "test-missing").await?.is_none());
    Ok(())
}
