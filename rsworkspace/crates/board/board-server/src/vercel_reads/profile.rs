use board_domain::thread::ActorProfile;
use http::{HeaderMap, StatusCode};
use sfv::{BareItem, Item, Parser, Version};
use url::Url;

use super::ReadError;

pub(super) const INVALID: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_profile",
    "invalid Vercel profile header",
);

pub(super) fn parse(headers: &HeaderMap) -> Result<Option<ActorProfile>, ReadError> {
    let all = headers.get_all("x-board-profile");
    let mut values = all.iter();
    let Some(raw) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(INVALID);
    }
    let raw = raw.to_str().map_err(|_| INVALID)?;
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let item: Item = Parser::new(raw)
        .with_version(Version::Rfc8941)
        .parse()
        .map_err(|_| INVALID)?;
    let name = match item.bare_item {
        BareItem::Token(token) => token.as_str().to_owned(),
        BareItem::String(string) => string.as_str().to_owned(),
        _ => return Err(INVALID),
    };
    if name.len() > 32
        || !name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        || !name.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
    {
        return Err(INVALID);
    }
    let avatar = match item.params.get("avatar") {
        Some(BareItem::String(value)) => {
            let value = value.as_str();
            let url = Url::parse(value).map_err(|_| INVALID)?;
            if (url.scheme() != "https"
                && !(url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1"))))
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return Err(INVALID);
            }
            Some(value.to_owned())
        }
        None => None,
        _ => return Err(INVALID),
    };
    Ok(Some(ActorProfile {
        name,
        avatar,
        workflow_repository: None,
        workflow_repository_id: None,
    }))
}
