use serde::Deserialize;

use super::OpenBaoCallError;

/// Sends a call and decodes its successful answer.
///
/// An answer can carry a secret: a token from a login, the material from a
/// data read. serde's own error text quotes the value it choked on, so a
/// decoding failure reports only where and what kind of error it was.
pub(crate) async fn send_json<T: for<'de> Deserialize<'de>>(
    request: reqwest::RequestBuilder,
) -> Result<T, OpenBaoCallError> {
    let body = send_for_body(request).await?;
    serde_json::from_str(&body).map_err(|error| {
        OpenBaoCallError::Backend(format!(
            "OpenBao answered with a malformed response ({:?} error at line {}, column {})",
            error.classify(),
            error.line(),
            error.column()
        ))
    })
}

/// Joins an API `path` onto `address` relative to it, so a path prefix the
/// address carries survives; addresses keep a trailing slash for this.
pub(crate) fn api_url(address: &url::Url, path: &str) -> Result<url::Url, url::ParseError> {
    address.join(path.trim_start_matches('/'))
}

pub(crate) async fn send_empty(request: reqwest::RequestBuilder) -> Result<(), OpenBaoCallError> {
    let response = request
        .send()
        .await
        .map_err(|error| OpenBaoCallError::Backend(error.to_string()))?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let body = response
        .text()
        .await
        .map_err(|error| OpenBaoCallError::Backend(error.to_string()))?;
    Err(OpenBaoCallError::Status { status, body })
}

async fn send_for_body(request: reqwest::RequestBuilder) -> Result<String, OpenBaoCallError> {
    let response = request
        .send()
        .await
        .map_err(|error| OpenBaoCallError::Backend(error.to_string()))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| OpenBaoCallError::Backend(error.to_string()))?;

    if !status.is_success() {
        return Err(OpenBaoCallError::Status { status, body });
    }
    Ok(body)
}
