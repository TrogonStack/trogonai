use futures_util::StreamExt;
use trogonai_harness_host::http::HttpError;

use super::*;

#[test]
fn only_an_intact_refusal_can_refine_the_status() {
    let quota = r#"{"error":{"code":"insufficient_quota"}}"#;
    let duplicate = r#"{"error":{"code":"rate_limit_exceeded","code":"insufficient_quota"}}"#;
    for (chunks, expected) in [
        (vec![Ok(quota.into())], Some(ProviderFailure::QuotaExhausted)),
        (vec![Ok(duplicate.into())], None),
        (vec![Ok(quota.into()), Err(HttpError::StreamStalled)], None),
        (vec![Ok(quota.into()), Ok(" ".repeat(MAX_REFUSAL_BYTES).into())], None),
    ] {
        let requests = Arc::new(Requests::default());
        let mut response = HttpResponse {
            status: 429,
            headers: Default::default(),
            body: Box::pin(stream::iter(chunks.clone())),
        };
        assert_eq!(refusal(&mut response, &requests), ProviderFailure::RateLimited);
        let mut observed = response.body;
        for chunk in chunks {
            assert_eq!(futures_executor::block_on(observed.next()), Some(chunk));
            assert_eq!(requests.failure(), None);
        }
        assert_eq!(futures_executor::block_on(observed.next()), None);
        assert_eq!(requests.failure(), expected);
    }
}
