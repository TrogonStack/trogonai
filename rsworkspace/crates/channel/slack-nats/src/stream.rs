use slack_types::{
    events::{SlackStreamStartRequest, SlackStreamStartResponse},
    subjects::SLACK_OUTBOUND_STREAM_START,
};
use trogon_nats::{NatsError, RequestClient, request};

pub async fn request_stream_start<N: RequestClient>(
    client: &N,
    req: &SlackStreamStartRequest,
) -> Result<SlackStreamStartResponse, NatsError> {
    request(client, SLACK_OUTBOUND_STREAM_START, req).await
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
