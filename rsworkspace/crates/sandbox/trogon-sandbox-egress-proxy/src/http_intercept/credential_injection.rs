//! The request as it goes to a host whose rule injects a credential. The
//! sandbox's own credentials never go upstream there, matched or not, so the
//! sandbox cannot use the host as an account it brings.

use trogon_sandbox_contract::{CredentialInjection, ShortLivedToken};

use super::{ParsedRequest, render_request};
use crate::header_syntax::fold_header_name;
use crate::request_decider::CREDENTIAL_HEADERS;

/// Rebuilds `request` (the copy going upstream) for a host whose rule
/// injects a credential. A [`CREDENTIAL_HEADERS`] header, or one named by the
/// rule, that the client sent stays only when it carried nothing but
/// sentinels, the `name=` of a cookie or an `Authorization` scheme; one a
/// filter set is the operator's and stays. A query parameter named
/// by the rule never stays: the query holds no sentinels. `token` then takes
/// the rule's place when the request matched it. The rest of the request is
/// kept as it was. The token value itself is never logged: this function's
/// only output is the byte buffer handed directly to the upstream write.
pub(super) fn inject(
    sent: &ParsedRequest,
    request: &ParsedRequest,
    injection: &CredentialInjection,
    token: Option<&ShortLivedToken>,
) -> Vec<u8> {
    let injected_header = match injection {
        CredentialInjection::Header(header) => Some(fold_header_name(header.as_str())),
        CredentialInjection::Query(_) => None,
    };
    let own: Vec<(&str, String)> = sent
        .client_headers()
        .iter()
        .filter_map(|(name, value)| {
            let folded = fold_header_name(name);
            if !CREDENTIAL_HEADERS.contains(&folded.as_str()) && injected_header.as_ref() != Some(&folded) {
                return None;
            }
            let split = sent.substitution().and_then(|scope| scope.split_sentinels(value));
            match split {
                Some((substituted, rest)) if !only_framing(&folded, &rest) => Some((name.as_str(), substituted)),
                Some(_) => None,
                None => Some((name.as_str(), value.clone())),
            }
        })
        .collect();

    let mut headers = request.headers.clone();
    headers.retain(|(name, value)| {
        !own.iter()
            .any(|(own_name, own_value)| own_name == name && own_value == value)
    });
    let mut target = request.target.clone();
    match injection {
        CredentialInjection::Header(name) => {
            // Only a matched request's header is replaced: on any other, a
            // substituted sentinel there is the operator's and stays.
            if token.is_some() {
                headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name.as_str()));
            }
            headers.extend(token.map(|token| (name.as_str().to_string(), token.expose_secret().to_string())));
        }
        CredentialInjection::Query(key) => target = without_query_key(&target, key, token),
    }

    if headers == request.headers && target == request.target {
        return request.raw.clone();
    }
    render_request(
        &request.method,
        &target,
        &headers,
        &request.raw[request.header_block_len..],
    )
}

impl ParsedRequest {
    /// The headers as the client sent them, before any filter's edits: what
    /// a filter adds is the operator's, not the sandbox's.
    pub(super) fn client_headers(&self) -> &[(String, String)] {
        self.client_headers.as_deref().unwrap_or(&self.headers)
    }
}

/// Whether `rest`, a credential header's value with its sentinels cut out,
/// holds nothing the sandbox could authenticate with. `folded` is the
/// header's folded name.
fn only_framing(folded: &str, rest: &str) -> bool {
    match folded {
        "cookie" => rest.split(';').all(|pair| {
            let pair = pair.trim();
            pair.is_empty() || pair.strip_suffix('=').is_some_and(|name| !name.contains('='))
        }),
        "authorization" | "proxy-authorization" => {
            rest.is_empty() || (rest.ends_with(' ') && !rest.trim_end().contains(char::is_whitespace))
        }
        _ => rest.is_empty(),
    }
}

/// `target` with every `key` parameter dropped from its query, and `key`
/// set to `token` when there is one. Every other parameter is kept as sent.
fn without_query_key(target: &str, key: &str, token: Option<&ShortLivedToken>) -> String {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let named = |pair: &str| pair.split_once('=').map_or(pair, |(name, _)| name) == key;
    if token.is_none() && !query.split('&').any(named) {
        return target.to_string();
    }
    let mut kept: Vec<String> = query
        .split('&')
        .filter(|pair| !pair.is_empty() && !named(pair))
        .map(str::to_string)
        .collect();
    kept.extend(token.map(|token| format!("{key}={}", token.expose_secret())));
    if kept.is_empty() {
        return path.to_string();
    }
    format!("{path}?{}", kept.join("&"))
}

#[cfg(test)]
mod tests;
