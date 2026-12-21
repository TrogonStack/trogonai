//! Test doubles shared by the integration tests: a scriptable fake DevTools
//! server, a fake password store, and request builders.

#![allow(dead_code, clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{FutureExt as _, SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use trogon_agent_vault_domain::domain::{SecretRef, SecretVersion};
use trogon_agent_vault_trusted_fill_worker::driver::FillConfig;
use trogon_agent_vault_trusted_fill_worker::ledger::MemoryLedger;
use trogon_agent_vault_trusted_fill_worker::passwords::{PasswordError, PasswordStore};
use trogon_std::SecretString;
use trogonai_proto::agent_vault::TrustedFillRequestCase;
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;

/// The password every test uses. It is test data, not a credential.
pub const PASSWORD: &str = "correct-horse-battery-staple-4711";
pub const USERNAME: &str = "alice@example.com";
/// Contact values every test uses. They are test data, not a real person.
pub const FULL_NAME: &str = "Alice Example";
pub const EMAIL: &str = "alice@example.com";
pub const PHONE: &str = "+1 555 0100";
pub const LINE1: &str = "1 Example Street";
pub const LINE2: &str = "Suite 5";
pub const CITY: &str = "Testville";
pub const REGION: &str = "IL";
pub const POSTAL_CODE: &str = "62701";
/// The country as the request carries it: an ISO 3166-1 alpha-2 code.
pub const COUNTRY: &str = "US";
/// The English name a `country-name` field is typed.
pub const COUNTRY_NAME: &str = "United States";

/// The autocomplete tokens of the address fields, in typing order.
pub const ADDRESS_TOKENS: [&str; 6] = [
    "address-line1",
    "address-line2",
    "address-level2",
    "address-level1",
    "postal-code",
    "country",
];

/// One command the fake browser received.
#[derive(Debug, Clone)]
pub struct Command {
    pub method: String,
    pub params: Value,
}

/// What the fake page does after Enter.
#[derive(Debug, Clone)]
pub enum OnSubmit {
    /// A matching password signs in: the form goes and the page moves.
    SignedIn { url: String },
    /// The same form comes back.
    FormAgain,
    /// The browser shows its network error page.
    Unreachable,
}

#[derive(Debug)]
struct Page {
    url: String,
    entry_id: i64,
    has_password: bool,
    has_username: bool,
    typed: Vec<String>,
    submitted: usize,
    /// Moves the page here as soon as the username has been typed.
    navigate_after_username: Option<String>,
    on_submit: OnSubmit,
    /// How many fields on the page carry each autocomplete token.
    contact_fields: std::collections::BTreeMap<String, usize>,
    /// The token of the field the last focus script selected.
    focused: Option<String>,
    /// What went into which contact field, in order.
    contact_typed: Vec<(String, String)>,
    /// Moves the page here as soon as the first contact value has been typed.
    navigate_after_contact: Option<String>,
}

/// A fake page's DevTools endpoint that records every command.
#[derive(Clone)]
pub struct FakeBrowser {
    page: Arc<Mutex<Page>>,
    commands: Arc<Mutex<Vec<Command>>>,
    pub addr: std::net::SocketAddr,
}

impl FakeBrowser {
    pub async fn start(url: &str, on_submit: OnSubmit) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let page = Arc::new(Mutex::new(Page {
            url: url.to_owned(),
            entry_id: 1,
            has_password: true,
            has_username: true,
            typed: Vec::new(),
            submitted: 0,
            navigate_after_username: None,
            on_submit,
            contact_fields: Default::default(),
            focused: None,
            contact_typed: Vec::new(),
            navigate_after_contact: None,
        }));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let browser = Self {
            page: page.clone(),
            commands: commands.clone(),
            addr,
        };
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (page, commands) = (page.clone(), commands.clone());
                tokio::spawn(async move {
                    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    while let Some(Ok(message)) = socket.next().await {
                        let Message::Text(text) = message else { continue };
                        let request: Value = serde_json::from_str(text.as_str()).unwrap();
                        let reply = answer(&page, &commands, &request);
                        if socket.send(Message::text(reply.to_string())).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        browser
    }

    pub fn directory_template(&self) -> String {
        format!("ws://{}/devtools/page/{{session}}", self.addr)
    }

    pub fn without_username_field(self) -> Self {
        self.page.lock().unwrap().has_username = false;
        self
    }

    pub fn navigating_after_username(self, url: &str) -> Self {
        self.page.lock().unwrap().navigate_after_username = Some(url.to_owned());
        self
    }

    /// The page has `count` fields marked with the autocomplete `token`.
    pub fn with_contact_field(self, token: &str, count: usize) -> Self {
        self.page.lock().unwrap().contact_fields.insert(token.to_owned(), count);
        self
    }

    /// A page with one field for each of name, email, tel and the address tokens.
    pub fn with_contact_form(self) -> Self {
        ["name", "email", "tel"]
            .into_iter()
            .chain(ADDRESS_TOKENS)
            .fold(self, |browser, token| browser.with_contact_field(token, 1))
    }

    pub fn navigating_after_contact(self, url: &str) -> Self {
        self.page.lock().unwrap().navigate_after_contact = Some(url.to_owned());
        self
    }

    /// The `(autocomplete token, text)` pairs typed into contact fields.
    pub fn contact_typed(&self) -> Vec<(String, String)> {
        self.page.lock().unwrap().contact_typed.clone()
    }

    pub fn commands(&self) -> Vec<Command> {
        self.commands.lock().unwrap().clone()
    }

    /// The texts typed with `Input.insertText`, in order.
    pub fn typed(&self) -> Vec<String> {
        self.page.lock().unwrap().typed.clone()
    }

    /// How many times Enter was pressed.
    pub fn submissions(&self) -> usize {
        self.page.lock().unwrap().submitted
    }

    /// Asserts the password was typed exactly once and appears in no other
    /// command, in particular no `Runtime.evaluate` expression.
    pub fn assert_password_only_typed(&self) {
        let commands = self.commands();
        let inserts: Vec<&Command> = commands.iter().filter(|c| c.method == "Input.insertText").collect();
        let typed: Vec<&str> = inserts.iter().map(|c| c.params["text"].as_str().unwrap()).collect();
        assert_eq!(
            typed,
            [USERNAME, PASSWORD],
            "the username, then the password, each once"
        );
        for command in commands.iter().filter(|c| c.method != "Input.insertText") {
            let text = command.params.to_string();
            assert!(
                !text.contains(PASSWORD),
                "the password leaked into {}: {}",
                command.method,
                command.method
            );
        }
        let evaluated = commands.iter().filter(|c| c.method == "Runtime.evaluate").count();
        assert!(evaluated > 0, "the fill located fields with Runtime.evaluate");
    }
}

/// The token after `prefix` in a script's leading `/*marker*/` comment.
fn marker<'a>(expression: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = expression.strip_prefix("/*")?.strip_prefix(prefix)?;
    rest.split("*/").next()
}

fn answer(page: &Mutex<Page>, commands: &Mutex<Vec<Command>>, request: &Value) -> Value {
    let id = request["id"].clone();
    let method = request["method"].as_str().unwrap().to_owned();
    let params = request["params"].clone();
    commands.lock().unwrap().push(Command {
        method: method.clone(),
        params: params.clone(),
    });
    let mut page = page.lock().unwrap();
    let result = match method.as_str() {
        "Page.getNavigationHistory" => json!({
            "currentIndex": 0,
            "entries": [{ "id": page.entry_id, "url": page.url }],
        }),
        "Runtime.evaluate" => {
            let expression = params["expression"].as_str().unwrap_or_default();
            let value = if expression.starts_with("/*focus:username*/") {
                json!({ "ok": page.has_password && page.has_username })
            } else if expression.starts_with("/*focus:password*/") {
                json!({ "ok": page.has_password })
            } else if expression.starts_with("/*probe*/") {
                json!({ "hasPassword": page.has_password })
            } else if let Some(token) = marker(expression, "contact:probe:") {
                json!({ "count": page.contact_fields.get(token).copied().unwrap_or(0) })
            } else if let Some(token) = marker(expression, "contact:focus:") {
                let ok = page.contact_fields.get(token) == Some(&1);
                page.focused = ok.then(|| token.to_owned());
                json!({ "ok": ok })
            } else {
                panic!("an unexpected script: {expression}");
            };
            json!({ "result": { "type": "object", "value": value } })
        }
        "Input.insertText" => {
            let text = params["text"].as_str().unwrap().to_owned();
            let was_username = text == USERNAME;
            if let Some(token) = page.focused.take() {
                page.contact_typed.push((token, text.clone()));
                if let Some(url) = page.navigate_after_contact.take() {
                    page.url = url;
                    page.entry_id += 1;
                }
            }
            page.typed.push(text);
            if was_username && let Some(url) = page.navigate_after_username.take() {
                page.url = url;
                page.entry_id += 1;
            }
            json!({})
        }
        "Input.dispatchKeyEvent" => {
            if params["type"] == "keyDown" && params["key"] == "Enter" {
                page.submitted += 1;
                let accepted = page.typed.last().is_some_and(|last| last == PASSWORD);
                page.entry_id += 1;
                match page.on_submit.clone() {
                    OnSubmit::SignedIn { url } if accepted => {
                        page.url = url;
                        page.has_password = false;
                    }
                    OnSubmit::Unreachable => {
                        page.url = "chrome-error://chromewebdata/".to_owned();
                        page.has_password = false;
                    }
                    OnSubmit::SignedIn { .. } | OnSubmit::FormAgain => {}
                }
            }
            json!({})
        }
        other => panic!("an unexpected command: {other}"),
    };
    json!({ "id": id, "result": result })
}

/// A password store holding one password, counting reads.
#[derive(Clone)]
pub struct FakePasswords {
    password: Option<&'static str>,
    pub reads: Arc<AtomicUsize>,
}

impl FakePasswords {
    pub fn holding(password: &'static str) -> Self {
        Self {
            password: Some(password),
            reads: Arc::default(),
        }
    }

    pub fn empty() -> Self {
        Self {
            password: None,
            reads: Arc::default(),
        }
    }
}

impl PasswordStore for FakePasswords {
    fn read<'a>(
        &'a self,
        _secret_ref: &'a SecretRef,
        _version: SecretVersion,
    ) -> BoxFuture<'a, Result<SecretString, PasswordError>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let result = self
            .password
            .map(|password| SecretString::new(password).unwrap())
            .ok_or(PasswordError::NotFound);
        async move { result }.boxed()
    }
}

/// Fast timings for tests against a fake page.
pub fn fast() -> FillConfig {
    FillConfig {
        command_timeout: Duration::from_secs(5),
        settle_timeout: Duration::from_millis(600),
        poll_interval: Duration::from_millis(10),
        ..FillConfig::default()
    }
}

pub fn sign_in_request(key: &str, session: &str) -> proto::TrustedFillRequest {
    proto::TrustedFillRequest {
        action: Some(TrustedFillRequestCase::SignIn(Box::new(
            proto::TrustedFillSignInRequest {
                secret_ref: "vault-item/abc".into(),
                username: USERNAME.into(),
                website: "example.com".into(),
                session_id: session.into(),
                idempotency_key: key.into(),
                secret_version: 1,
                allowed_origin: None,
            },
        ))),
    }
}

/// A ledger private to one worker.
pub fn memory_ledger() -> Arc<MemoryLedger> {
    Arc::new(MemoryLedger::new(Duration::from_secs(900)))
}

/// The values `contact_request` carries, in the order they are typed.
pub const CONTACT_VALUES: [&str; 9] = [
    FULL_NAME,
    EMAIL,
    PHONE,
    LINE1,
    LINE2,
    CITY,
    REGION,
    POSTAL_CODE,
    COUNTRY,
];

pub fn contact_request(key: &str, session: &str, origin: &str, submit: bool) -> proto::TrustedFillRequest {
    proto::TrustedFillRequest {
        action: Some(TrustedFillRequestCase::FillContact(Box::new(
            proto::TrustedFillContactRequest {
                full_name: Some(FULL_NAME.into()),
                email: Some(EMAIL.into()),
                phone: Some(PHONE.into()),
                postal_address: buffa::MessageField::some(
                    trogonai_proto::agent_vault::types_v1alpha1::ContactAddress {
                        address_lines: vec![LINE1.into(), LINE2.into()],
                        locality: Some(CITY.into()),
                        region: Some(REGION.into()),
                        postal_code: Some(POSTAL_CODE.into()),
                        country_code: Some(COUNTRY.into()),
                        ..Default::default()
                    },
                ),
                session_id: session.into(),
                idempotency_key: key.into(),
                allowed_origin: Some(origin.into()),
                submit: Some(submit),
            },
        ))),
    }
}
