//! Host backend for the `url-opener` import of the `desktop-tool` world.
//!
//! A guest asks to open a target and the host decides. The decision has parts
//! the guest cannot influence: a per-call authorizer that sees the exact
//! target before anything is launched, a scheme rule that lets only `http` and
//! `https` URLs through, a path rule that opens only an existing path resolved
//! by the host, and a ceiling of one launch per call. The launcher itself is
//! injected, so a test never opens a window.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use http::Uri;
use trogonai_harness_host::{CancelToken, LaunchOutcome, UrlOpener};
use wasmtime::component::{HasSelf, Linker};

/// Generated guest contract for the `desktop-tool` world.
#[allow(missing_docs)]
pub mod bindings;

use bindings::trogonstack::trogonai_tool::url_opener::{self, OpenError};

mod constants;
use constants::LAUNCHES_PER_CALL;

type DesktopData = HasSelf<DesktopService>;

/// What the host lets `desktop-tool` components open, and how.
#[derive(Clone)]
pub struct DesktopAdmission {
    /// The launcher a granted open goes through.
    pub opener: Arc<dyn UrlOpener>,
    /// The directory `~/` stands for, when the host has one.
    pub home: Option<PathBuf>,
}

/// An admission bound to the one workspace root relative paths start in.
#[derive(Clone)]
pub struct DesktopGrant {
    root: PathBuf,
    home: Option<PathBuf>,
    opener: Arc<dyn UrlOpener>,
}

impl DesktopGrant {
    /// Grants opens rooted at `root` under `admission`.
    pub fn new(root: &Path, admission: &DesktopAdmission) -> std::io::Result<Self> {
        Ok(Self {
            root: root.canonicalize()?,
            home: admission.home.clone(),
            opener: Arc::clone(&admission.opener),
        })
    }
}

/// What a guest asked to open, shown to the authorizer exactly as sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopRequest {
    /// The URL or path string the guest passed to `open`.
    pub target: String,
}

type DesktopAuthorizer = Arc<dyn Fn(&DesktopRequest) -> bool + Send + Sync>;

#[derive(Clone)]
enum Policy {
    Denied,
    Granted {
        grant: Arc<DesktopGrant>,
        authorizer: DesktopAuthorizer,
    },
}

/// Per-store desktop policy for the guest's `url-opener` import.
pub struct DesktopService {
    policy: Policy,
    cancellation: Option<CancelToken>,
    launches: u32,
}

impl DesktopService {
    /// A service that refuses every open.
    #[must_use]
    pub fn denied() -> Self {
        Self {
            policy: Policy::Denied,
            cancellation: None,
            launches: 0,
        }
    }

    /// A service that opens what `grant` allows, once an authorizer approves.
    #[must_use]
    pub fn admitted(grant: DesktopGrant) -> Self {
        Self {
            policy: Policy::Granted {
                grant: Arc::new(grant),
                authorizer: Arc::new(|_| false),
            },
            ..Self::denied()
        }
    }

    /// Sets the policy that decides whether a target may be opened.
    #[must_use]
    pub fn with_authorizer(mut self, authorize: impl Fn(&DesktopRequest) -> bool + Send + Sync + 'static) -> Self {
        if let Policy::Granted { authorizer, .. } = &mut self.policy {
            *authorizer = Arc::new(authorize);
        }
        self
    }

    /// Makes `cancellation` the token that stops opens from now on.
    #[must_use]
    pub fn with_cancellation(mut self, cancellation: CancelToken) -> Self {
        self.cancellation = Some(cancellation);
        self
    }

    /// Replaces the token that stops opens from now on.
    pub fn set_cancellation(&mut self, cancellation: CancelToken) {
        self.cancellation = Some(cancellation);
    }

    fn prepare(&mut self, target: String) -> Result<Launch, OpenError> {
        let Policy::Granted { grant, authorizer } = &self.policy else {
            return Err(OpenError::Denied);
        };
        if !authorizer(&DesktopRequest { target: target.clone() }) || self.launches >= LAUNCHES_PER_CALL {
            return Err(OpenError::Denied);
        }
        self.launches += 1;
        if self.cancellation.as_ref().is_some_and(CancelToken::is_cancelled) {
            return Err(OpenError::Failed);
        }
        let resolved = resolve(&target, &grant.root, grant.home.as_deref())?;
        Ok(Launch {
            opener: Arc::clone(&grant.opener),
            target: resolved,
        })
    }
}

struct Launch {
    opener: Arc<dyn UrlOpener>,
    target: String,
}

impl Launch {
    async fn run(self) -> Result<(), OpenError> {
        match self.opener.launch(&self.target).await {
            LaunchOutcome::Opened => Ok(()),
            LaunchOutcome::Unsupported => Err(OpenError::Unavailable),
            LaunchOutcome::Ended(_) | LaunchOutcome::NotLaunched => Err(OpenError::Failed),
        }
    }
}

fn scheme_of(target: &str) -> Option<&str> {
    let end = target.find(':')?;
    let scheme = &target[..end];
    let mut chars = scheme.chars();
    chars
        .next()
        .filter(char::is_ascii_alphabetic)
        .filter(|_| chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
        .map(|_| scheme)
}

fn resolve(target: &str, root: &Path, home: Option<&Path>) -> Result<String, OpenError> {
    if target.is_empty() || target.chars().any(char::is_control) {
        return Err(OpenError::InvalidUrl);
    }
    if let Some(scheme) = scheme_of(target) {
        if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
            return Err(OpenError::InvalidUrl);
        }
        let uri = target.parse::<Uri>().map_err(|_| OpenError::InvalidUrl)?;
        if uri.authority().is_none_or(|authority| authority.host().is_empty()) {
            return Err(OpenError::InvalidUrl);
        }
        return Ok(target.to_owned());
    }
    let expanded = match target.strip_prefix("~/").or((target == "~").then_some("")) {
        Some(rest) => home.ok_or(OpenError::Failed)?.join(rest),
        None => PathBuf::from(target),
    };
    let full = if expanded.is_absolute() {
        expanded
    } else {
        root.join(expanded)
    };
    full.canonicalize()
        .ok()
        .and_then(|path| path.to_str().map(str::to_owned))
        .ok_or(OpenError::Failed)
}

/// Adds only the `url-opener` import to a role linker.
pub fn add_to_linker<T: Send>(linker: &mut Linker<T>, get: fn(&mut T) -> &mut DesktopService) -> wasmtime::Result<()> {
    url_opener::add_to_linker::<T, DesktopData>(linker, get)
}

impl url_opener::Host for DesktopService {}

impl<T: Send> url_opener::HostWithStore<T> for DesktopData {
    fn open(
        accessor: &wasmtime::component::Accessor<T, Self>,
        target: String,
    ) -> impl Future<Output = Result<(), OpenError>> + Send {
        let prepared = accessor.with(|mut access| access.get().prepare(target));
        async move { prepared?.run().await }
    }
}

#[cfg(test)]
mod tests;
