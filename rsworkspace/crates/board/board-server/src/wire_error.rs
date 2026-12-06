use axum::response::IntoResponse;
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct WireError<'a> {
    pub code: &'a str,
    pub message: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct ErrorEnvelope<'a> {
    pub error: WireError<'a>,
}

pub(crate) fn failure(error: connectrpc::ConnectError) -> axum::response::Response {
    (
        error.http_status(),
        axum::Json(WireError {
            code: error.code.as_str(),
            message: error.message.as_deref(),
        }),
    )
        .into_response()
}
