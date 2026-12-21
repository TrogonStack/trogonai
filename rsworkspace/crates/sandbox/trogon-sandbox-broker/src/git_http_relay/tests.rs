use bytes::Bytes;
use futures::{StreamExt as _, stream};

use super::*;

#[test]
fn rejects_requests_outside_the_exact_repository_and_operation() -> anyhow::Result<()> {
    for (method, path, exact) in [
        (Method::GET, "/repository.git/info/refs?service=git-upload-pack", true),
        (Method::GET, "/repository.git/info/refs?service=git-receive-pack", false),
        (
            Method::GET,
            "/repository.git/info/refs?service=git-upload-pack&next=other",
            false,
        ),
        (Method::GET, "/other.git/info/refs?service=git-upload-pack", false),
        (Method::POST, "/repository.git/git-upload-pack", true),
        (Method::POST, "/repository.git/git-upload-pack?path=other", false),
        (Method::POST, "/repository.git/git-receive-pack", false),
        (Method::POST, "/repository.git/%67it-upload-pack", false),
        (Method::DELETE, "/repository.git/git-upload-pack", false),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/x-git-upload-pack-request")
            .body(Body::empty())?;
        assert_eq!(
            RemoteRequest::from_guest(&request, GitCredentialOperation::Fetch).is_some(),
            exact
        );
    }
    Ok(())
}

#[tokio::test]
async fn response_drops_authorization_material_even_when_split_across_chunks() {
    let hidden = b"synthetic-auth-header";
    let input = stream::iter([
        Ok::<_, ()>(Bytes::from_static(b"prefixsynthetic-")),
        Ok(Bytes::from_static(b"auth-header-suffix")),
    ]);
    let result: Vec<_> = response_stream::without_credentials(input, vec![hidden.to_vec()])
        .collect()
        .await;
    assert!(result.iter().any(Result::is_err));
    assert!(
        result
            .iter()
            .flatten()
            .all(|chunk| !chunk.windows(hidden.len()).any(|window| window == hidden))
    );
}
