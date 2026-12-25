//! Card capture and payment against a Stripe-compatible HTTP API.
//!
//! A hosted-capture handle is a PaymentMethod id (`pm_...`) or a SetupIntent
//! id (`seti_...`) the hosted card form produced. The token reference is the
//! PaymentMethod id. The API key is read once from the environment variable
//! the configuration names, held in a [`SecretString`], and sent only as the
//! bearer credential. No response body, handle or key is ever logged or put in
//! an error.

use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use trogon_agent_vault_domain::domain::{
    CardExpiry, CardRejectionReason, IdempotencyKey, LastFour, Money, ProcessorChargeRef, ProcessorTokenRef,
    UseFailureReason,
};
use trogon_std::SecretString;
use trogon_std::env::{ReadEnv, SystemEnv};
use url::Url;

use crate::plaintext::CaptureHandle;
use crate::ports::{CardCaptureProcessor, CardCheck, PaymentProcessor, PortError, TokenizedCard};

/// Where the processor lives and how to authenticate to it.
#[derive(Clone)]
pub struct StripeConfig {
    base_url: Url,
    api_key: SecretString,
    timeout: Duration,
}

/// Why the processor configuration could not be built.
#[derive(Debug, thiserror::Error)]
pub enum StripeConfigError {
    #[error("the processor base URL is not a valid URL")]
    BaseUrl,
    #[error("environment variable {0} is not set")]
    MissingKey(String),
    #[error("environment variable {0} is empty")]
    EmptyKey(String),
}

impl StripeConfig {
    pub fn new(base_url: &str, api_key: SecretString) -> Result<Self, StripeConfigError> {
        let base_url = Url::parse(base_url).map_err(|_| StripeConfigError::BaseUrl)?;
        Ok(Self {
            base_url,
            api_key,
            timeout: Duration::from_secs(20),
        })
    }

    /// Reads the key from the environment variable named `key_env`.
    pub fn from_env(base_url: &str, key_env: &str) -> Result<Self, StripeConfigError> {
        let raw = SystemEnv
            .var(key_env)
            .map_err(|_| StripeConfigError::MissingKey(key_env.to_owned()))?;
        let key = SecretString::new(raw).map_err(|_| StripeConfigError::EmptyKey(key_env.to_owned()))?;
        Self::new(base_url, key)
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl std::fmt::Debug for StripeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StripeConfig")
            .field("base_url", &self.base_url.as_str())
            .field("api_key", &"***")
            .finish()
    }
}

/// Card capture and payment over HTTP.
#[derive(Clone)]
pub struct StripeProcessor {
    http: reqwest::Client,
    config: StripeConfig,
    now: fn() -> (u32, u32),
}

/// The transport result before a caller decides what it means.
struct Reply {
    status: StatusCode,
    body: Vec<u8>,
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Deserialize, Default)]
struct ErrorBody {
    #[serde(default)]
    code: Option<String>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct SetupIntent {
    status: String,
    payment_method: Option<String>,
}

#[derive(Deserialize)]
struct PaymentMethod {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    customer: Option<String>,
    #[serde(default)]
    card: Option<CardDetails>,
}

#[derive(Deserialize)]
struct CardDetails {
    last4: String,
    exp_month: u32,
    exp_year: u32,
}

#[derive(Deserialize)]
struct PaymentIntent {
    id: String,
    status: String,
}

impl StripeProcessor {
    pub fn new(config: StripeConfig) -> Result<Self, PortError> {
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .map_err(|_| PortError::Unavailable("could not build the HTTP client".into()))?;
        Ok(Self {
            http,
            config,
            now: current_year_month,
        })
    }

    /// Replaces the clock the expiry check reads: `(year, month)`.
    pub fn with_clock(mut self, now: fn() -> (u32, u32)) -> Self {
        self.now = now;
        self
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        form: Option<String>,
        idempotency_key: Option<&str>,
    ) -> Result<Reply, ()> {
        let Ok(url) = self.config.base_url.join(path) else {
            return Err(());
        };
        let mut request = self.http.request(method, url).bearer_auth(self.config.api_key.as_str());
        if let Some(key) = idempotency_key {
            request = request.header("Idempotency-Key", key);
        }
        if let Some(body) = form {
            request = request
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(body);
        }
        let response = request.send().await.map_err(|_| ())?;
        let status = response.status();
        let body = response.bytes().await.map_err(|_| ())?.to_vec();
        Ok(Reply { status, body })
    }

    fn error_body(reply: &Reply) -> ErrorBody {
        serde_json::from_slice::<ErrorEnvelope>(&reply.body)
            .map(|envelope| envelope.error)
            .unwrap_or_default()
    }

    /// A reply the caller could not use, as a port error.
    fn port_error(reply: &Reply) -> PortError {
        let body = Self::error_body(reply);
        let detail = body.code.or(body.kind).unwrap_or_else(|| "unspecified".to_owned());
        if reply.status.is_server_error() || reply.status == StatusCode::TOO_MANY_REQUESTS {
            PortError::Unavailable(format!("processor answered {} ({detail})", reply.status.as_u16()))
        } else {
            PortError::Rejected(format!("processor answered {} ({detail})", reply.status.as_u16()))
        }
    }

    async fn payment_method(&self, id: &str) -> Result<Option<PaymentMethod>, PortError> {
        let unavailable = || PortError::Unavailable("processor could not be reached".into());
        let reply = self
            .send(Method::GET, &format!("v1/payment_methods/{id}"), None, None)
            .await
            .map_err(|()| unavailable())?;
        if reply.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !reply.status.is_success() {
            return Err(Self::port_error(&reply));
        }
        serde_json::from_slice(&reply.body)
            .map(Some)
            .map_err(|_| PortError::Rejected("processor sent an unreadable payment method".into()))
    }

    async fn tokenize_handle(&self, handle: &CaptureHandle) -> Result<TokenizedCard, PortError> {
        let raw = handle.as_str();
        let method_id = if raw.starts_with("seti_") {
            let reply = self
                .send(Method::GET, &format!("v1/setup_intents/{raw}"), None, None)
                .await
                .map_err(|()| PortError::Unavailable("processor could not be reached".into()))?;
            if !reply.status.is_success() {
                return Err(Self::port_error(&reply));
            }
            let intent: SetupIntent = serde_json::from_slice(&reply.body)
                .map_err(|_| PortError::Rejected("processor sent an unreadable setup intent".into()))?;
            if intent.status != "succeeded" {
                return Err(PortError::Rejected(format!("setup intent is {}", intent.status)));
            }
            intent
                .payment_method
                .ok_or_else(|| PortError::Rejected("setup intent has no payment method".into()))?
        } else {
            raw.to_owned()
        };
        let method = self
            .payment_method(&method_id)
            .await?
            .ok_or_else(|| PortError::Rejected("the capture handle names no payment method".into()))?;
        let card = method
            .card
            .filter(|_| method.kind == "card")
            .ok_or_else(|| PortError::Rejected("the payment method is not a card".into()))?;
        let rejected = |what: &str| PortError::Rejected(format!("processor sent an invalid {what}"));
        Ok(TokenizedCard {
            token_ref: ProcessorTokenRef::parse(method.id).map_err(|_| rejected("token"))?,
            last_four: LastFour::parse(card.last4).map_err(|_| rejected("last four"))?,
            expiry: CardExpiry::new(card.exp_month, card.exp_year).map_err(|_| rejected("expiry"))?,
        })
    }

    /// Checks the card locally, then asks the processor to confirm a
    /// SetupIntent for off-session use, which is what approves the card for
    /// later charges. `key` goes out as the `Idempotency-Key` header, so a
    /// repeat after a crash confirms once and sees the same outcome.
    async fn verify_token(&self, token: &ProcessorTokenRef, key: &IdempotencyKey) -> Result<CardCheck, PortError> {
        let Some(method) = self.payment_method(token.as_str()).await? else {
            return Ok(CardCheck::Rejected(CardRejectionReason::Inactive));
        };
        let Some(card) = method.card.filter(|_| method.kind == "card") else {
            return Ok(CardCheck::Rejected(CardRejectionReason::UnsupportedCard));
        };
        let (year, month) = (self.now)();
        if (card.exp_year, card.exp_month) < (year, month) {
            return Ok(CardCheck::Rejected(CardRejectionReason::Expired));
        }
        let body = {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            form.append_pair("payment_method", token.as_str())
                .append_pair("confirm", "true")
                .append_pair("usage", "off_session")
                .append_pair("automatic_payment_methods[enabled]", "true")
                .append_pair("automatic_payment_methods[allow_redirects]", "never");
            if let Some(customer) = method.customer.as_deref() {
                form.append_pair("customer", customer);
            }
            form.finish()
        };
        let reply = self
            .send(Method::POST, "v1/setup_intents", Some(body), Some(key.as_str()))
            .await
            .map_err(|()| PortError::Unavailable("processor could not be reached".into()))?;
        if reply.status == StatusCode::PAYMENT_REQUIRED
            || (reply.status == StatusCode::BAD_REQUEST
                && Self::error_body(&reply).kind.as_deref() == Some("card_error"))
        {
            return Ok(CardCheck::Rejected(CardRejectionReason::Declined));
        }
        if !reply.status.is_success() {
            return Err(Self::port_error(&reply));
        }
        let intent: SetupIntent = serde_json::from_slice(&reply.body)
            .map_err(|_| PortError::Rejected("processor sent an unreadable setup intent".into()))?;
        match intent.status.as_str() {
            "succeeded" => Ok(CardCheck::Verified),
            "requires_action" | "requires_payment_method" | "canceled" => {
                Ok(CardCheck::Rejected(CardRejectionReason::Declined))
            }
            other => Err(PortError::Unavailable(format!("setup intent is {other}"))),
        }
    }

    /// Charges `token`. `key` goes out as the `Idempotency-Key` header, so a
    /// repeated call for the same attempt charges once.
    pub async fn charge_with_key(
        &self,
        token: &ProcessorTokenRef,
        amount: &Money,
        key: &IdempotencyKey,
    ) -> Result<ProcessorChargeRef, UseFailureReason> {
        let unavailable = UseFailureReason::ProcessorUnavailable;
        let method = match self.payment_method(token.as_str()).await {
            Ok(Some(method)) => method,
            Ok(None) => return Err(UseFailureReason::ItemUnavailable),
            Err(_) => return Err(unavailable),
        };
        let body = {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            form.append_pair("amount", &amount.amount_minor().to_string())
                .append_pair("currency", &amount.currency().as_str().to_ascii_lowercase())
                .append_pair("payment_method", token.as_str())
                .append_pair("confirm", "true")
                .append_pair("off_session", "true")
                .append_pair("automatic_payment_methods[enabled]", "true")
                .append_pair("automatic_payment_methods[allow_redirects]", "never");
            if let Some(customer) = method.customer.as_deref() {
                form.append_pair("customer", customer);
            }
            form.finish()
        };
        let reply = self
            .send(Method::POST, "v1/payment_intents", Some(body), Some(key.as_str()))
            .await
            .map_err(|()| unavailable)?;
        if reply.status == StatusCode::PAYMENT_REQUIRED {
            return Err(UseFailureReason::CardDeclined);
        }
        if reply.status == StatusCode::NOT_FOUND {
            return Err(UseFailureReason::ItemUnavailable);
        }
        if !reply.status.is_success() {
            return Err(unavailable);
        }
        let intent: PaymentIntent = serde_json::from_slice(&reply.body).map_err(|_| unavailable)?;
        match intent.status.as_str() {
            "succeeded" => ProcessorChargeRef::parse(intent.id).map_err(|_| unavailable),
            "requires_action" | "requires_payment_method" | "canceled" => Err(UseFailureReason::CardDeclined),
            _ => Err(unavailable),
        }
    }

    async fn forget_token(&self, token: &ProcessorTokenRef, key: &IdempotencyKey) -> Result<(), PortError> {
        let reply = self
            .send(
                Method::POST,
                &format!("v1/payment_methods/{}/detach", token.as_str()),
                Some(String::new()),
                Some(key.as_str()),
            )
            .await
            .map_err(|()| PortError::Unavailable("processor could not be reached".into()))?;
        if reply.status.is_success() || reply.status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        // A method never attached to a customer has nothing to detach.
        let body = Self::error_body(&reply);
        if reply.status == StatusCode::BAD_REQUEST && body.code.as_deref() == Some("payment_method_not_attached") {
            return Ok(());
        }
        Err(Self::port_error(&reply))
    }
}

fn current_year_month() -> (u32, u32) {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() / 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = i64::try_from(days).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (u32::try_from(year).unwrap_or(0), u32::try_from(month).unwrap_or(1))
}

// Tokenize is a read, so the key is not sent: a repeat is harmless.
impl CardCaptureProcessor for StripeProcessor {
    fn tokenize<'a>(
        &'a self,
        handle: &'a CaptureHandle,
        _key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<TokenizedCard, PortError>> {
        self.tokenize_handle(handle).boxed()
    }
}

impl PaymentProcessor for StripeProcessor {
    fn verify<'a>(
        &'a self,
        token: &'a ProcessorTokenRef,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<CardCheck, PortError>> {
        self.verify_token(token, key).boxed()
    }

    fn charge<'a>(
        &'a self,
        token: &'a ProcessorTokenRef,
        amount: &'a Money,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<ProcessorChargeRef, UseFailureReason>> {
        self.charge_with_key(token, amount, key).boxed()
    }

    fn forget<'a>(
        &'a self,
        token: &'a ProcessorTokenRef,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<(), PortError>> {
        self.forget_token(token, key).boxed()
    }
}
