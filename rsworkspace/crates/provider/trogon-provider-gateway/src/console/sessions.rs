//! The browser holds only an opaque cookie. A consumed login stays revocable
//! while the Console relay exchanges the authorization code outside the lock.
//!
//! The verified ID token stays here, beside the session it belongs to, so the Console server can attach it to calls
//! it makes for the person (Board accepts it as a bearer). It lives only as long as the session and is never logged.

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep session support files grouped under the sessions directory"
    )
)]
#[path = "sessions/constants.rs"]
mod constants;
#[cfg(test)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep session tests grouped under the sessions directory"
    )
)]
#[path = "sessions/tests.rs"]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime};

use aws_lc_rs::{constant_time, rand};
use axum::http::{HeaderMap, HeaderValue, header::COOKIE};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};

use constants::{COOKIE_ATTRIBUTES, COOKIE_NAME, LOGIN_TTL, MAX_ENTRIES, RANDOM_BYTES, SESSION_TTL, SWEEP_INTERVAL};

/// The person's verified ID token. A secret: it has no `Debug` output and leaves this module only through `expose`.
#[derive(Clone)]
pub struct Credential(String);

impl Credential {
    pub(super) fn new(token: String) -> Self {
        Self(token)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credential(..)")
    }
}

type Entries = HashMap<SessionId, Entry>;

#[derive(Clone, Default)]
pub(super) struct Sessions {
    entries: Arc<Mutex<Entries>>,
}

pub(super) struct Login {
    pub(super) cookie: HeaderValue,
    pub(super) state: String,
    pub(super) nonce: String,
    pub(super) challenge: String,
}

pub(super) struct Pending {
    id: SessionId,
    pub(super) verifier: String,
    pub(super) nonce: String,
}

struct Entry {
    deadline: Instant,
    expires: SystemTime,
    phase: Phase,
}

enum Phase {
    Waiting {
        state: String,
        pending: Pending,
    },
    Exchanging,
    Active {
        person: SubjectPrincipal,
        login: SessionId,
        credential: Credential,
    },
}

impl Entry {
    fn live(&self) -> bool {
        Instant::now() < self.deadline && SystemTime::now() < self.expires
    }

    fn replaces(&self, id: SessionId) -> bool {
        // A logout can still carry the login cookie if the exchange finished
        // before the browser received the rotated cookie.
        matches!(&self.phase, Phase::Active { login, .. } if *login == id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SessionId([u8; 32]);

impl SessionId {
    fn digest(value: &str) -> Self {
        Self(Sha256::digest(value.as_bytes()).into())
    }

    fn issue(ttl: Duration) -> Option<(Self, HeaderValue)> {
        let value = random_value()?;
        let mut cookie = HeaderValue::from_str(&format!(
            "{COOKIE_NAME}={value}; {COOKIE_ATTRIBUTES}; Max-Age={}",
            ttl.as_secs()
        ))
        .ok()?;
        cookie.set_sensitive(true);
        Some((Self::digest(&value), cookie))
    }
}

enum Browser {
    New,
    Known(SessionId),
}

impl Browser {
    fn parse(headers: &HeaderMap) -> Option<Self> {
        let mut browser = Self::New;
        for header in headers.get_all(COOKIE) {
            for pair in header.to_str().ok()?.split(';') {
                let (name, value) = pair.trim().split_once('=')?;
                if name.trim() != COOKIE_NAME {
                    continue;
                }
                if name != COOKIE_NAME
                    || matches!(browser, Self::Known(_))
                    || value.len() != base64::encoded_len(RANDOM_BYTES, false)?
                {
                    return None;
                }
                let mut bytes = [0_u8; RANDOM_BYTES];
                if URL_SAFE_NO_PAD.decode_slice(value, &mut bytes).ok()? != RANDOM_BYTES {
                    return None;
                }
                browser = Self::Known(SessionId::digest(value));
            }
        }
        Some(browser)
    }

    fn revoke(&self, entries: &mut Entries) {
        if let Self::Known(id) = self {
            entries.retain(|key, entry| key != id && !entry.replaces(*id));
        }
    }
}

impl Sessions {
    /// Sessions that also drop expired entries, and the credentials they hold, on a timer. Every session operation
    /// already prunes them, so this only matters when nobody signs in or calls for a while. The task ends once the
    /// sessions are dropped.
    pub(super) fn swept() -> Self {
        Self::swept_every(SWEEP_INTERVAL)
    }

    fn swept_every(period: Duration) -> Self {
        let sessions = Self::default();
        let entries = Arc::downgrade(&sessions.entries);
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(period);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticks.tick().await;
                if !sweep(&entries) {
                    break;
                }
            }
        });
        sessions
    }

    /// The entries with every expired one already removed. At most `MAX_ENTRIES` are scanned.
    fn lock(&self) -> Option<MutexGuard<'_, Entries>> {
        let mut entries = self.entries.lock().ok()?;
        entries.retain(|_, entry| entry.live());
        Some(entries)
    }

    pub(super) fn begin(&self, headers: &HeaderMap) -> Option<Login> {
        let browser = Browser::parse(headers)?;
        let (id, cookie) = SessionId::issue(LOGIN_TTL)?;
        let verifier = random_value()?;
        let login = Login {
            cookie,
            state: random_value()?,
            nonce: random_value()?,
            challenge: URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        };
        let mut entries = self.lock()?;
        browser.revoke(&mut entries);
        if entries.len() >= MAX_ENTRIES || entries.contains_key(&id) {
            return None;
        }
        entries.insert(
            id,
            Entry {
                deadline: Instant::now().checked_add(LOGIN_TTL)?,
                expires: SystemTime::now().checked_add(LOGIN_TTL)?,
                phase: Phase::Waiting {
                    state: login.state.clone(),
                    pending: Pending {
                        id,
                        verifier,
                        nonce: login.nonce.clone(),
                    },
                },
            },
        );
        Some(login)
    }

    pub(super) fn consume(&self, headers: &HeaderMap, state: &str) -> Option<Pending> {
        let Browser::Known(id) = Browser::parse(headers)? else {
            return None;
        };
        let mut entries = self.lock()?;
        let entry = entries.get_mut(&id).filter(|entry| entry.live())?;
        let Phase::Waiting { state: expected, .. } = &entry.phase else {
            return None;
        };
        constant_time::verify_slices_are_equal(state.as_bytes(), expected.as_bytes()).ok()?;
        match std::mem::replace(&mut entry.phase, Phase::Exchanging) {
            Phase::Waiting { pending, .. } => Some(pending),
            _ => None,
        }
    }

    pub(super) fn establish(
        &self,
        pending: Pending,
        person: SubjectPrincipal,
        expires: SystemTime,
        credential: Credential,
    ) -> Option<HeaderValue> {
        let mut entries = self.lock()?;
        let login = entries.remove(&pending.id)?;
        if !matches!(login.phase, Phase::Exchanging) || !login.live() || person.kind() != PrincipalKind::Person {
            return None;
        }
        let start = Instant::now();
        let ttl = expires.duration_since(SystemTime::now()).ok()?.min(SESSION_TTL);
        if ttl.as_secs() == 0 {
            return None;
        }
        let (id, cookie) = SessionId::issue(ttl)?;
        if entries.contains_key(&id) || id == pending.id {
            return None;
        }
        entries.insert(
            id,
            Entry {
                deadline: start.checked_add(ttl)?,
                expires,
                phase: Phase::Active {
                    person,
                    login: pending.id,
                    credential,
                },
            },
        );
        Some(cookie)
    }

    // Bind a pending provider consent to this exact session, including
    // when two browsers have authenticated as the same principal.
    pub(super) fn binding(&self, headers: &HeaderMap) -> Option<[u8; 32]> {
        let Browser::Known(id) = Browser::parse(headers)? else {
            return None;
        };
        self.authenticate(headers).map(|_| id.0)
    }

    pub(super) fn authenticate(&self, headers: &HeaderMap) -> Option<SubjectPrincipal> {
        self.active(headers).map(|(person, _)| person)
    }

    pub(super) fn remaining(&self, headers: &HeaderMap) -> Option<Duration> {
        self.active(headers).map(|(_, remaining)| remaining)
    }

    fn active(&self, headers: &HeaderMap) -> Option<(SubjectPrincipal, Duration)> {
        let Browser::Known(id) = Browser::parse(headers)? else {
            return None;
        };
        let mut entries = self.lock()?;
        let entry = entries.get(&id)?;
        if !entry.live() {
            entries.remove(&id);
            return None;
        }
        match &entry.phase {
            Phase::Active { person, .. } => {
                let monotonic = entry.deadline.checked_duration_since(Instant::now())?;
                let wall = entry.expires.duration_since(SystemTime::now()).ok()?;
                let ttl = monotonic.min(wall);
                (!ttl.is_zero()).then(|| (person.clone(), ttl))
            }
            _ => None,
        }
    }

    /// The signed-in person's ID token, for as long as the session is live.
    pub(super) fn credential(&self, headers: &HeaderMap) -> Option<Credential> {
        let Browser::Known(id) = Browser::parse(headers)? else {
            return None;
        };
        let mut entries = self.lock()?;
        let entry = entries.get(&id)?;
        if !entry.live() {
            entries.remove(&id);
            return None;
        }
        match &entry.phase {
            Phase::Active { credential, .. } => Some(credential.clone()),
            _ => None,
        }
    }

    /// The signed-in person as the JSON the Console web server forwards to its
    /// Agent Vault bridge: `principalId` for display and `subject` for the NATS
    /// subject token. `None` when the cookie names no live session.
    pub(super) fn identity(&self, headers: &HeaderMap) -> Option<String> {
        let person = self.authenticate(headers)?;
        serde_json::to_string(&serde_json::json!({
            "principalId": person.principal_id().as_str(),
            "subject": person.id().as_str(),
        }))
        .ok()
    }

    pub(super) fn logout(&self, headers: &HeaderMap) -> HeaderValue {
        if let Some(browser) = Browser::parse(headers)
            && let Some(mut entries) = self.lock()
        {
            browser.revoke(&mut entries);
        }
        let mut cookie =
            HeaderValue::from_static("__Host-trogon_console=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0");
        cookie.set_sensitive(true);
        cookie
    }
}

/// Removes expired entries. False once the sessions are gone, which ends the sweep.
fn sweep(entries: &Weak<Mutex<Entries>>) -> bool {
    let Some(entries) = entries.upgrade() else {
        return false;
    };
    if let Ok(mut entries) = entries.lock() {
        entries.retain(|_, entry| entry.live());
    }
    true
}

fn random_value() -> Option<String> {
    let mut bytes = [0_u8; RANDOM_BYTES];
    rand::fill(&mut bytes).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}
