//! Per-request decisions on traffic the proxy sees as HTTP: plain requests
//! relayed for an explicit proxy client and decrypted requests of a
//! terminated TLS connection. The destination was already admitted by the
//! policy; a [`RequestFilter`] then allows or denies the one request by its
//! method, path and headers.
//!
//! The declarative [`PolicyRequestFilter`] evaluates the `request_rules` of a
//! [`NetworkPolicy`]. The trait is the seam a callback supplied by the
//! embedding process plugs into without touching the relays.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use trogon_sandbox_contract::Host;
use trogon_sandbox_contract::{EgressViolationReason, HttpMethod, NetworkPolicy, RefusedRequest};
use trogon_sandbox_contract::{RequestRule, RequestRuleAction};
use trogon_sandbox_protocol::{RequestSummary, first_matching_request_rule};

use crate::call_counters::{CallCounters, CallSlot};
use crate::header_mutator::HeaderMutator;
use crate::header_syntax::fold_header_name;
use crate::proxy_headers::without_proxy_headers;
use crate::request_body::RequestBody;
use crate::request_decision::{RequestAllow, RequestDenial};
use crate::violation::ViolationReporter;

mod constants;
use constants::HOP_BY_HOP_HEADERS;

/// The headers a request carries once its hop-by-hop headers, and every
/// header its `Connection` header names, are gone, the
/// ones that frame the body or name the host included. The caller puts back
/// the framing and the `Host` the proxy does. Names match in any spelling of `-`,
/// `_` and `.`, as a folded match does.
pub(crate) fn without_hop_by_hop(headers: &[(String, String)]) -> Cow<'_, [(String, String)]> {
    let named: Vec<String> = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
        .flat_map(|(_, value)| value.split(','))
        .map(|token| fold_header_name(token.trim()))
        .collect();
    let dropped = |name: &str| {
        let folded = fold_header_name(name);
        HOP_BY_HOP_HEADERS.contains(&folded.as_str()) || named.contains(&folded)
    };
    if headers.iter().any(|(name, _)| dropped(name)) {
        Cow::Owned(headers.iter().filter(|(name, _)| !dropped(name)).cloned().collect())
    } else {
        Cow::Borrowed(headers)
    }
}

/// Whether a request arrived inside a terminated TLS tunnel or as plain HTTP.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum RequestScheme {
    Http,
    Https,
}

impl RequestScheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

/// The request-target in the forms a request callback receives. `spelled` is the
/// path and query as the client wrote them, without a fragment and with every
/// byte outside ASCII percent-encoded; `normalized` is the same target with
/// dot segments and repeated or backward slashes resolved; `ambiguous` says
/// the two can name different resources.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct TargetForms {
    pub spelled: String,
    pub normalized: String,
    pub ambiguous: bool,
}

/// One request as a filter sees it. `path` is the request-target without its
/// query, spelled as it will be forwarded, and `query` is the text after the
/// first `?`. `sni` is the server name the client sent in its TLS handshake.
#[derive(Debug, Clone, Copy)]
pub struct RequestView<'a> {
    pub host: &'a Host,
    pub port: u16,
    pub method: &'a HttpMethod,
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub sni: Option<&'a str>,
    pub headers: &'a [(String, String)],
    /// `None` when the proxy does not hold the body at the time it decides.
    pub body: Option<RequestBody<'a>>,
    pub scheme: RequestScheme,
    /// `None` for a request whose target was not read in its two forms.
    pub forms: Option<&'a TargetForms>,
}

/// The verdict on one request. `Allow` and `Deny` are the plain verdicts;
/// the others carry the edits a request decision can.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RequestDecision {
    Allow,
    Deny,
    AllowWith(RequestAllow),
    DenyWith(RequestDenial),
}

impl From<bool> for RequestDecision {
    fn from(allowed: bool) -> Self {
        if allowed { Self::Allow } else { Self::Deny }
    }
}

impl RequestDecision {
    pub fn is_allow(&self) -> bool {
        matches!(self, Self::Allow | Self::AllowWith(_))
    }
}

#[async_trait]
pub trait RequestFilter: Send + Sync {
    async fn decide(&self, request: &RequestView<'_>) -> RequestDecision;
}

/// The `request_rules` of a policy: the first rule that matches decides, and
/// a request no rule matches is allowed. A rule that allows up to a call
/// limit counts in `counters`, which outlive the connection.
#[derive(Debug, Clone)]
pub struct PolicyRequestFilter {
    rules: Vec<RequestRule>,
    counters: Arc<CallCounters>,
}

impl PolicyRequestFilter {
    pub fn from_policy(policy: &NetworkPolicy, counters: &Arc<CallCounters>) -> Option<Self> {
        match policy {
            NetworkPolicy::UserDefined { request_rules, .. } if !request_rules.is_empty() => Some(Self {
                rules: request_rules.clone(),
                counters: Arc::clone(counters),
            }),
            _ => None,
        }
    }
}

impl PolicyRequestFilter {
    /// The rules' verdict, and the place a capped rule holds for the request
    /// in its window. The place is given back if dropped, so a caller that
    /// still refuses the request commits it only once the request goes out.
    pub(crate) fn check(&self, request: &RequestView<'_>) -> (RequestDecision, Option<CallSlot>) {
        let summary = RequestSummary {
            host: request.host,
            port: request.port,
            method: request.method,
            path: request.path,
            headers: request.headers,
        };
        let Some(rule) = first_matching_request_rule(&self.rules, &summary) else {
            return (RequestDecision::Allow, None);
        };
        match rule.action {
            RequestRuleAction::Allow => (RequestDecision::Allow, None),
            RequestRuleAction::Deny => (RequestDecision::Deny, None),
            RequestRuleAction::AllowUpTo(limit) => match self.counters.reserve(rule, limit, Instant::now()) {
                Some(slot) => (RequestDecision::Allow, Some(slot)),
                None => (
                    RequestDecision::DenyWith(RequestDenial::call_limit_reached(limit)),
                    None,
                ),
            },
        }
    }
}

/// Used as a filter on its own, the rules count every request a capped rule
/// allows as they decide it, so a filter combined after them in [`all_of`]
/// that refuses the request does not give its place back.
#[async_trait]
impl RequestFilter for PolicyRequestFilter {
    async fn decide(&self, request: &RequestView<'_>) -> RequestDecision {
        let (decision, slot) = self.check(request);
        if let Some(slot) = slot {
            slot.commit();
        }
        decision
    }
}

/// A filter that asks each of `filters` in turn: the first denial wins and
/// the header edits and response hooks of the allows are merged.
pub fn all_of(filters: Vec<Arc<dyn RequestFilter>>) -> Arc<dyn RequestFilter> {
    Arc::new(AllOf(filters))
}

struct AllOf(Vec<Arc<dyn RequestFilter>>);

#[async_trait]
impl RequestFilter for AllOf {
    async fn decide(&self, request: &RequestView<'_>) -> RequestDecision {
        let mut allowed = RequestAllow::new();
        for filter in &self.0 {
            match filter.decide(request).await {
                RequestDecision::Allow => {}
                RequestDecision::AllowWith(allow) => allowed.merge(allow),
                denial => return denial,
            }
        }
        if allowed.is_empty() {
            RequestDecision::Allow
        } else {
            RequestDecision::AllowWith(allowed)
        }
    }
}

/// Told about each request a filter denied on a terminated connection, so it
/// can be recorded as a violation.
#[async_trait]
pub trait DeniedRequestObserver: Send + Sync {
    async fn request_denied(&self, host: &str, port: u16, request: RefusedRequest, reason: EgressViolationReason);
}

#[async_trait]
impl DeniedRequestObserver for ViolationReporter {
    async fn request_denied(&self, host: &str, port: u16, request: RefusedRequest, reason: EgressViolationReason) {
        self.report_request_denied(host, port, request, reason).await;
    }
}

/// The filter that applies to a connection and where its denials are
/// reported.
#[derive(Clone)]
pub struct RequestChecks {
    rules: Option<PolicyRequestFilter>,
    filter: Option<Arc<dyn RequestFilter>>,
    observer: Option<Arc<dyn DeniedRequestObserver>>,
    plaintext_header_set: bool,
    mutator: Option<Arc<dyn HeaderMutator>>,
    plaintext_mutator: Option<Arc<dyn HeaderMutator>>,
}

impl std::fmt::Debug for RequestChecks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestChecks").finish_non_exhaustive()
    }
}

impl RequestChecks {
    /// The checks a connection under `policy` runs: the policy's own rules
    /// and the filter the embedding process supplied, if any. `None` when
    /// neither exists, so connections nothing applies to are left alone.
    pub(crate) fn assembled(
        policy: &NetworkPolicy,
        counters: &Arc<CallCounters>,
        custom: Option<&Arc<dyn RequestFilter>>,
        observer: Option<&Arc<dyn DeniedRequestObserver>>,
        plaintext_header_set: bool,
        header_mutator: Option<&Arc<dyn HeaderMutator>>,
        plaintext_header_mutator: Option<&Arc<dyn HeaderMutator>>,
    ) -> Option<Self> {
        let rules = PolicyRequestFilter::from_policy(policy, counters);
        if rules.is_none() && custom.is_none() && header_mutator.is_none() && plaintext_header_mutator.is_none() {
            return None;
        }
        Some(Self {
            rules,
            filter: custom.cloned(),
            observer: observer.cloned(),
            plaintext_header_set,
            mutator: header_mutator.cloned(),
            plaintext_mutator: plaintext_header_mutator.cloned(),
        })
    }

    pub fn new(filter: Arc<dyn RequestFilter>) -> Self {
        Self {
            rules: None,
            filter: Some(filter),
            observer: None,
            plaintext_header_set: false,
            mutator: None,
            plaintext_mutator: None,
        }
    }

    /// Lets an allow set headers on a request that arrived in cleartext.
    /// Without it such an allow is refused rather than forwarded without the
    /// headers it relied on.
    pub fn with_plaintext_header_set(mut self, enabled: bool) -> Self {
        self.plaintext_header_set = enabled;
        self
    }

    pub(crate) fn plaintext_header_set(&self) -> bool {
        self.plaintext_header_set
    }

    /// Edits the headers of every terminated request just before it goes
    /// upstream.
    pub fn with_header_mutator(mut self, mutator: Arc<dyn HeaderMutator>) -> Self {
        self.mutator = Some(mutator);
        self
    }

    /// The same for requests that arrive in cleartext, off unless set.
    pub fn with_plaintext_header_mutator(mut self, mutator: Arc<dyn HeaderMutator>) -> Self {
        self.plaintext_mutator = Some(mutator);
        self
    }

    pub(crate) fn mutator(&self) -> Option<&Arc<dyn HeaderMutator>> {
        self.mutator.as_ref()
    }

    pub(crate) fn plaintext_mutator(&self) -> Option<&Arc<dyn HeaderMutator>> {
        self.plaintext_mutator.as_ref()
    }

    pub fn with_observer(mut self, observer: Arc<dyn DeniedRequestObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    /// The policy's rules decide first, then the supplied filter. An allow
    /// may come with a capped rule's place in its window, which the caller
    /// commits once the request goes out; dropping it gives the place back.
    pub(crate) async fn decide(&self, request: &RequestView<'_>) -> (RequestDecision, Option<CallSlot>) {
        if self.rules.is_none() && self.filter.is_none() {
            return (RequestDecision::Allow, None);
        }
        let headers = without_proxy_headers(request.headers);
        let request = RequestView {
            headers: &headers,
            ..*request
        };
        let (decision, slot) = match &self.rules {
            Some(rules) => rules.check(&request),
            None => (RequestDecision::Allow, None),
        };
        match &self.filter {
            Some(filter) if decision.is_allow() => {
                let decision = filter.decide(&request).await;
                let slot = slot.filter(|_| decision.is_allow());
                (decision, slot)
            }
            _ => (decision, slot),
        }
    }

    pub(crate) async fn report_denied(
        &self,
        host: &str,
        port: u16,
        request: RefusedRequest,
        reason: EgressViolationReason,
    ) {
        if let Some(observer) = &self.observer {
            observer.request_denied(host, port, request, reason).await;
        }
    }
}

#[cfg(test)]
mod tests;
