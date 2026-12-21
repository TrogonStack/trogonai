//! Drives one form: reads the page's origin from the browser, then either
//! fills a login (username and password, submit, decide whether it was
//! accepted) or fills contact fields.
//!
//! Every script here is a constant: the contact scripts differ only by one
//! autocomplete token from a closed set, never by a value. Usernames,
//! passwords and contact values are typed with `Input.insertText` into
//! whichever field a script focused.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::{Instant, sleep};
use trogon_std::SecretString;
use url::Url;

use crate::cdp::{CdpClient, CdpError};
use crate::failure::FillFailure;
use crate::origin::Origin;
use crate::request::ContactField;

/// Shared helpers of the page scripts. The marker comment on each script lets
/// a test double tell them apart; it has no effect in a browser.
const HELPERS: &str = r#"
const visible = (e) => {
  const r = e.getBoundingClientRect();
  const s = getComputedStyle(e);
  return !e.disabled && r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none';
};
const passwordField = Array.from(document.querySelectorAll('input[type="password"]')).filter(visible)[0] || null;
"#;

fn script(marker: &str, body: &str) -> String {
    format!("/*{marker}*/(() => {{{HELPERS}{body}}})()")
}

/// Focuses and selects the username field: the last visible text-like input
/// before the password field in the same form (or document).
pub fn focus_username_script() -> String {
    script(
        "focus:username",
        r#"
if (!passwordField) return { ok: false };
const scope = passwordField.form || document;
const kinds = ['text', 'email', 'tel', 'search', 'url'];
let user = null;
for (const c of scope.querySelectorAll('input')) {
  const kind = (c.getAttribute('type') || 'text').toLowerCase();
  if (kinds.includes(kind) && visible(c) && (c.compareDocumentPosition(passwordField) & Node.DOCUMENT_POSITION_FOLLOWING)) user = c;
}
if (!user) return { ok: false };
user.focus();
user.select();
return { ok: document.activeElement === user };
"#,
    )
}

/// Focuses and selects the visible password field.
pub fn focus_password_script() -> String {
    script(
        "focus:password",
        r#"
if (!passwordField) return { ok: false };
passwordField.focus();
passwordField.select();
return { ok: document.activeElement === passwordField };
"#,
    )
}

/// The script body that finds the contact fields marked with the autocomplete
/// token `TOKEN`: visible, enabled, writable text-like inputs and textareas.
fn contact_matches(token: &str) -> String {
    format!(
        r#"
const TOKEN = '{token}';
const kinds = ['text', 'email', 'tel', 'search', 'url'];
const matches = Array.from(document.querySelectorAll('input, textarea')).filter((e) => {{
  if (e.tagName === 'INPUT' && !kinds.includes((e.getAttribute('type') || 'text').toLowerCase())) return false;
  if (e.readOnly || !visible(e)) return false;
  return (e.getAttribute('autocomplete') || '').toLowerCase().split(/\s+/).includes(TOKEN);
}});
"#
    )
}

/// Counts the visible fields marked with the autocomplete `token`.
pub fn contact_probe_script(token: &str) -> String {
    let body = format!("{}return {{ count: matches.length }};", contact_matches(token));
    script(&format!("contact:probe:{token}"), &body)
}

/// Focuses and selects the one visible field marked with the autocomplete
/// `token`. Two matches are ambiguous and focus nothing.
pub fn contact_focus_script(token: &str) -> String {
    let body = format!(
        "{}if (matches.length !== 1) return {{ ok: false }};\nmatches[0].focus();\nmatches[0].select();\nreturn {{ ok: document.activeElement === matches[0] }};",
        contact_matches(token)
    );
    script(&format!("contact:focus:{token}"), &body)
}

/// Reports whether a visible password field is on the page.
pub fn probe_script() -> String {
    script("probe", "return { hasPassword: passwordField !== null };")
}

/// What, besides the login form going away, counts as signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuccessCondition {
    /// No visible password field remains on the page.
    LoginFormGone,
    /// The page's path starts with this prefix, such as `/account`.
    PathPrefix(String),
}

/// Timing and success settings of a fill.
#[derive(Debug, Clone)]
pub struct FillConfig {
    /// How long one DevTools command may take.
    pub command_timeout: Duration,
    /// How long after submitting the outcome may take to show.
    pub settle_timeout: Duration,
    pub poll_interval: Duration,
    pub success: SuccessCondition,
}

impl Default for FillConfig {
    fn default() -> Self {
        Self {
            command_timeout: Duration::from_secs(10),
            settle_timeout: Duration::from_secs(10),
            poll_interval: Duration::from_millis(150),
            success: SuccessCondition::LoginFormGone,
        }
    }
}

fn browser_error(error: CdpError) -> FillFailure {
    FillFailure::BrowserUnavailable(error.to_string())
}

fn incomplete(error: CdpError) -> FillFailure {
    FillFailure::Incomplete(error.to_string())
}

/// A snapshot of where the page is.
struct Location {
    entry_id: i64,
    url: String,
}

/// Fills one page.
pub struct SignInDriver<'a> {
    cdp: &'a mut CdpClient,
    allowed: &'a Origin,
    config: &'a FillConfig,
}

impl<'a> SignInDriver<'a> {
    pub fn new(cdp: &'a mut CdpClient, allowed: &'a Origin, config: &'a FillConfig) -> Self {
        Self { cdp, allowed, config }
    }

    /// The page's current URL from the browser's navigation history, which the
    /// page's own scripts cannot rewrite.
    async fn location(&mut self) -> Result<Location, CdpError> {
        let history = self.cdp.call("Page.getNavigationHistory", json!({})).await?;
        let index = history
            .get("currentIndex")
            .and_then(Value::as_u64)
            .ok_or(CdpError::Protocol)?;
        let entry = history
            .get("entries")
            .and_then(Value::as_array)
            .and_then(|entries| entries.get(usize::try_from(index).ok()?))
            .ok_or(CdpError::Protocol)?;
        Ok(Location {
            entry_id: entry.get("id").and_then(Value::as_i64).ok_or(CdpError::Protocol)?,
            url: entry
                .get("url")
                .and_then(Value::as_str)
                .ok_or(CdpError::Protocol)?
                .to_owned(),
        })
    }

    /// Refuses unless the page is on the allowed origin right now.
    pub async fn verify_origin(&mut self) -> Result<(), FillFailure> {
        let location = self.location().await.map_err(browser_error)?;
        if self.allowed.matches_page(&location.url) {
            return Ok(());
        }
        let actual =
            Origin::of_page(&location.url).map_or_else(|| "a page with no web origin".to_owned(), |o| o.to_string());
        Err(FillFailure::OriginMismatch {
            expected: self.allowed.to_string(),
            actual,
        })
    }

    async fn evaluate(&mut self, expression: String) -> Result<Value, CdpError> {
        let result = self
            .cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": false }),
            )
            .await?;
        if result.get("exceptionDetails").is_some() {
            return Err(CdpError::Protocol);
        }
        Ok(result.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    async fn focus(&mut self, script: String) -> Result<bool, CdpError> {
        Ok(self
            .evaluate(script)
            .await?
            .get("ok")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    async fn has_password_field(&mut self) -> Result<bool, CdpError> {
        Ok(self
            .evaluate(probe_script())
            .await?
            .get("hasPassword")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    async fn press_enter(&mut self) -> Result<(), CdpError> {
        for kind in ["keyDown", "keyUp"] {
            let mut event = json!({
                "type": kind, "key": "Enter", "code": "Enter",
                "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13,
            });
            if kind == "keyDown" {
                event["text"] = json!("\r");
            }
            self.cdp.call("Input.dispatchKeyEvent", event).await?;
        }
        Ok(())
    }

    /// Types the username and the password, submits, and waits for the page to
    /// show whether the login was accepted. Re-checks the origin before the
    /// password is typed.
    pub async fn fill_and_submit(&mut self, username: &str, password: &SecretString) -> Result<(), FillFailure> {
        if !self.focus(focus_username_script()).await.map_err(browser_error)? {
            return Err(FillFailure::FieldNotFound("username"));
        }
        self.cdp.insert_text(username).await.map_err(incomplete)?;
        // The username is typed: whatever stops the fill now is final, because
        // a retry would type it again.
        self.type_password_and_submit(password)
            .await
            .map_err(FillFailure::after_typing)
    }

    async fn type_password_and_submit(&mut self, password: &SecretString) -> Result<(), FillFailure> {
        // The page may have moved while the username was typed.
        self.verify_origin().await?;
        if !self.focus(focus_password_script()).await.map_err(incomplete)? {
            return Err(FillFailure::Incomplete(
                "the password field is gone after the username was entered".to_owned(),
            ));
        }
        let before = self.location().await.map_err(incomplete)?;
        self.verify_origin().await?;
        self.cdp.insert_text(password.as_str()).await.map_err(incomplete)?;
        self.press_enter().await.map_err(incomplete)?;
        self.await_outcome(before.entry_id).await
    }

    /// Fills the contact `fields` into the fields the page marks with the
    /// matching autocomplete tokens, and presses Enter only when `submit`.
    ///
    /// Every field must be on the page, exactly once, before anything is
    /// typed. The origin is checked before each value is typed. The values are
    /// personal data and go only through `Input.insertText`.
    pub async fn fill_contact(&mut self, fields: &[(ContactField, String)], submit: bool) -> Result<(), FillFailure> {
        let mut located = Vec::with_capacity(fields.len());
        for (field, value) in fields {
            located.push(self.locate(*field, value).await?);
        }
        for (index, (field, token, value)) in located.iter().enumerate() {
            let step = self.type_contact_field(*field, token, value);
            if index == 0 {
                step.await?;
            } else {
                step.await.map_err(FillFailure::after_typing)?;
            }
        }
        if submit {
            let enter = async {
                self.verify_origin().await?;
                self.press_enter().await.map_err(incomplete)
            };
            enter.await.map_err(FillFailure::after_typing)?;
        }
        Ok(())
    }

    /// Finds the token the page marks `field` with, trying the field's tokens in
    /// order. A token the page uses once is the one; a token it uses twice is
    /// ambiguous and refused rather than guessed.
    async fn locate(
        &mut self,
        field: ContactField,
        value: &str,
    ) -> Result<(ContactField, &'static str, String), FillFailure> {
        for (token, value) in field.candidates(value) {
            let count = self
                .evaluate(contact_probe_script(token))
                .await
                .map_err(browser_error)?
                .get("count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            match count {
                0 => {}
                1 => return Ok((field, token, value)),
                _ => break,
            }
        }
        Err(FillFailure::FieldNotFound(field.label()))
    }

    async fn type_contact_field(&mut self, field: ContactField, token: &str, value: &str) -> Result<(), FillFailure> {
        if !self.focus(contact_focus_script(token)).await.map_err(browser_error)? {
            return Err(FillFailure::FieldNotFound(field.label()));
        }
        // The page may have moved since the last check; the value is typed only
        // while the focused page is on the allowed origin.
        self.verify_origin().await?;
        self.cdp.insert_text(value).await.map_err(incomplete)
    }

    fn on_success_path(&self, url: &str) -> bool {
        match &self.config.success {
            SuccessCondition::LoginFormGone => false,
            SuccessCondition::PathPrefix(prefix) => Url::parse(url).is_ok_and(|url| url.path().starts_with(prefix)),
        }
    }

    async fn await_outcome(&mut self, entry_before: i64) -> Result<(), FillFailure> {
        let deadline = Instant::now() + self.config.settle_timeout;
        let mut form_gone_polls = 0u8;
        let mut last_form = None;
        let mut navigated = false;
        loop {
            sleep(self.config.poll_interval).await;
            if let Ok(location) = self.location().await {
                if location.url.starts_with("chrome-error:") {
                    return Err(FillFailure::SiteUnreachable);
                }
                navigated |= location.entry_id != entry_before;
                let form = self.has_password_field().await.ok();
                if form.is_some() {
                    last_form = form;
                }
                match (&self.config.success, form) {
                    (SuccessCondition::PathPrefix(_), _) if self.on_success_path(&location.url) => return Ok(()),
                    (SuccessCondition::LoginFormGone, Some(false)) => {
                        // Twice in a row, so a document between two pages is not mistaken for the account.
                        form_gone_polls += 1;
                        if form_gone_polls >= 2 {
                            return Ok(());
                        }
                    }
                    _ => form_gone_polls = 0,
                }
            }
            if Instant::now() >= deadline {
                return Err(if last_form.is_none() && !navigated {
                    FillFailure::Incomplete("the page did not answer after submitting".to_owned())
                } else {
                    FillFailure::CredentialsRejected
                });
            }
        }
    }
}
