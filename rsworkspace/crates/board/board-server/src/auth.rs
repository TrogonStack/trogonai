use serde::Serialize;
use spicedb::{Consistency, ObjectReference, SubjectReference};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use a2a_auth_callout::{
    AudienceAccount,
    credentials::oidc::{BearerToken, JwksOidcVerifier, OidcIssuerUrl, OidcRoots, OidcVerifier},
};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::board::{AccessContext, Grantee, Permission, Principal, PrincipalId, vercel_projects_group};
use board_runtime::{Store, access::Caller};
use connectrpc::{ConnectError, ErrorCode};

use crate::sign_in::{BrowserRoutes, BrowserSessions, PublicUrl, SessionId, SignInReadiness};
pub use audiences::{AuthorizedParties, accepted_audiences};
use serde::Deserialize;
use trogon_dashboard_auth::{
    DashboardAuthentication,
    proxy::{ProxyIdentity, TrustedProxy},
};

mod github;

pub(crate) fn valid_profile(p: &str) -> bool {
    !p.is_empty() && p.len() <= 64 && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[async_trait::async_trait]
pub trait Authority: Send + Sync {
    fn supports_github_claims(&self) -> bool {
        false
    }

    /// An ingress bearer is an ambient browser credential, never a workload handle.
    fn trusted_proxy(&self) -> Option<&TrustedProxy> {
        None
    }

    async fn external_caller(
        &self,
        _store: &Store,
        _board: &str,
        _identity: &ProxyIdentity,
        _profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        Err(ConnectError::new(
            ErrorCode::Unauthenticated,
            "external sessions disabled",
        ))
    }

    async fn caller(
        &self,
        store: &Store,
        board: &str,
        bearer: &str,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError>;
    /// The caller behind a browser session cookie. Authorities without browser sign-in reject every session.
    async fn session_caller(
        &self,
        _store: &Store,
        _board: &str,
        _session: &SessionId,
        _profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        Err(ConnectError::new(
            ErrorCode::Unauthenticated,
            "bearer credential required",
        ))
    }
    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError>;
    async fn assignment_identity(&self, store: &Store, board: &str, id: &str) -> Result<Option<Caller>, ConnectError>;
    async fn is_vercel_project_member(&self, caller: &Caller, team: &str, environment: &str) -> Result<bool> {
        Ok(matches!(caller.access.principal, Principal::Workload(_))
            && caller.access.groups.contains(&vercel_projects_group(team, environment)))
    }
    async fn recall(
        &self,
        _store: &Store,
        _board: &str,
        _owner: &board_domain::watcher::Owner,
    ) -> anyhow::Result<Option<Caller>> {
        Ok(None)
    }
}

#[derive(Serialize)]
struct CheckPermission<'a> {
    consistency: Consistency,
    resource: ObjectReference<'a>,
    permission: &'a str,
    subject: SubjectReference<'a>,
}

/// Certificates that verify the SpiceDB endpoint in addition to the bundled public roots.
pub struct SpiceDbRoots(Vec<reqwest::Certificate>);

impl SpiceDbRoots {
    pub fn from_pem(pem: &[u8]) -> Result<Self> {
        let certificates = reqwest::Certificate::from_pem_bundle(pem)?;
        ensure!(
            !certificates.is_empty(),
            "the SpiceDB CA bundle holds no PEM certificates"
        );
        Ok(Self(certificates))
    }
}

fn graph_client(roots: SpiceDbRoots) -> Result<reqwest::Client> {
    let builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none());
    Ok(roots
        .0
        .into_iter()
        .fold(builder, reqwest::ClientBuilder::add_root_certificate)
        .build()?)
}

#[derive(Clone)]
pub struct TenantAuthority {
    verifier: Arc<dyn OidcVerifier>,
    github_verifier: Option<Arc<JwksOidcVerifier>>,
    account: AudienceAccount,
    graph: reqwest::Client,
    check_url: reqwest::Url,
    graph_token: String,
    sessions: Option<SessionSource>,
}

/// Where browser session cookies resolve. Sign-in that is still pending refuses every cookie as unavailable rather
/// than letting it through or reading it as a missing credential.
#[derive(Clone)]
enum SessionSource {
    External(TrustedProxy),
    Ready(Box<BrowserSessions>),
    SignIn(SignInReadiness),
}

#[derive(Deserialize)]
struct Check {
    permissionship: String,
}

impl TenantAuthority {
    pub async fn discover(
        issuer: &str,
        audience: &str,
        account: &str,
        graph_url: &str,
        graph_token: String,
    ) -> Result<Self> {
        Self::discover_accepting(
            issuer,
            &OidcRoots::default(),
            accepted_audiences(audience, None)?,
            account,
            graph_url,
            graph_token,
        )
        .await
    }

    /// Like [`Self::discover`], accepting a bearer token minted for any of `audiences`, such as the Console's own
    /// OIDC client alongside Board's. `issuer_roots` verify the issuer in addition to the bundled public roots.
    pub async fn discover_accepting(
        issuer: &str,
        issuer_roots: &OidcRoots,
        audiences: Vec<String>,
        account: &str,
        graph_url: &str,
        graph_token: String,
    ) -> Result<Self> {
        ensure!(
            !account.trim().is_empty() && !audiences.is_empty() && !graph_token.is_empty(),
            "tenant, OIDC audience and SpiceDB credential are required"
        );
        let verifier =
            JwksOidcVerifier::discover_trusting(OidcIssuerUrl::parse(issuer)?, audiences.clone(), issuer_roots).await?;
        let verifier = AuthorizedParties::new(Arc::new(verifier), &audiences)?;
        Self::with_verifier(Arc::new(verifier), account, graph_url, graph_token)
    }

    pub fn with_verifier(
        verifier: Arc<dyn OidcVerifier>,
        account: &str,
        graph_url: &str,
        graph_token: String,
    ) -> Result<Self> {
        ensure!(!graph_token.is_empty(), "SpiceDB credential is required");
        let check_url = reqwest::Url::parse(graph_url)?.join("/v1/permissions/check")?;
        let local = check_url
            .host_str()
            .is_some_and(|h| h == "localhost" || h.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback()));
        ensure!(
            check_url.scheme() == "https" || (check_url.scheme() == "http" && local),
            "SpiceDB requires HTTPS or a loopback endpoint"
        );
        let graph = graph_client(SpiceDbRoots(Vec::new()))?;
        Ok(Self {
            verifier,
            github_verifier: None,
            account: AudienceAccount::try_new(account)?,
            graph,
            check_url,
            graph_token,
            sessions: None,
        })
    }

    /// Share the API's issuer discovery and tenant between HTTP authentication and session discovery.
    pub fn with_trusted_proxy(self, config: &DashboardAuthentication) -> Result<(Self, BrowserRoutes)> {
        let proxy = TrustedProxy::with_verifier(config, self.account.as_str(), self.verifier.clone())?;
        let routes = BrowserRoutes::TrustedProxy(proxy.clone(), PublicUrl::parse(&config.spec.public_origin)?);
        Ok((
            Self {
                sessions: Some(SessionSource::External(proxy)),
                ..self
            },
            routes,
        ))
    }

    /// Accept browser session cookies minted by sign-in.
    pub fn with_browser_sessions(self, sessions: BrowserSessions) -> Self {
        Self {
            sessions: Some(SessionSource::Ready(Box::new(sessions))),
            ..self
        }
    }

    /// Accept browser session cookies once `sign_in` is ready; until then refuse them as unavailable.
    pub fn with_browser_sign_in(self, sign_in: SignInReadiness) -> Self {
        Self {
            sessions: Some(SessionSource::SignIn(sign_in)),
            ..self
        }
    }

    pub fn with_spicedb_roots(self, roots: SpiceDbRoots) -> Result<Self> {
        Ok(Self {
            graph: graph_client(roots)?,
            ..self
        })
    }

    pub async fn discover_github(self, audience: &str) -> Result<Self> {
        ensure!(!audience.trim().is_empty(), "GitHub OIDC audience is required");
        let verifier = JwksOidcVerifier::discover(OidcIssuerUrl::parse(github::ISSUER)?, vec![audience.into()]).await?;
        Ok(self.with_github_verifier(Arc::new(verifier)))
    }

    /// Supply a verifier pinned to the GitHub Actions issuer and the board audience.
    pub fn with_github_verifier(mut self, verifier: Arc<JwksOidcVerifier>) -> Self {
        self.github_verifier = Some(verifier);
        self
    }

    async fn check(&self, ty: &str, id: &str, perm: &str, subject: &str) -> Result<bool, ConnectError> {
        let payload = CheckPermission {
            consistency: Consistency::fully_consistent(),
            resource: ObjectReference {
                object_type: ty,
                object_id: id,
            },
            permission: perm,
            subject: SubjectReference {
                object: ObjectReference {
                    object_type: "board_identity",
                    object_id: subject,
                },
            },
        };
        let unavailable = || ConnectError::new(ErrorCode::Unavailable, "membership service unavailable");
        let response = self
            .graph
            .post(self.check_url.clone())
            .bearer_auth(&self.graph_token)
            .json(&payload)
            .send()
            .await
            .map_err(|_| unavailable())?
            .error_for_status()
            .map_err(|_| unavailable())?
            .json::<Check>()
            .await
            .map_err(|_| unavailable())?;
        Ok(response.permissionship == "PERMISSIONSHIP_HAS_PERMISSION")
    }

    async fn group_member(&self, name: &str, subject: &str) -> Result<bool, ConnectError> {
        let group = format!(
            "{}/{}",
            URL_SAFE_NO_PAD.encode(self.account.as_str()),
            URL_SAFE_NO_PAD.encode(name.as_bytes())
        );
        self.check("board_group", &group, "member", subject).await
    }
}

#[async_trait::async_trait]
impl Authority for TenantAuthority {
    fn trusted_proxy(&self) -> Option<&TrustedProxy> {
        match &self.sessions {
            Some(SessionSource::External(proxy)) => Some(proxy),
            _ => None,
        }
    }

    async fn external_caller(
        &self,
        store: &Store,
        board: &str,
        identity: &ProxyIdentity,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        if profile.is_some_and(|p| !valid_profile(p)) {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid principal-scoped profile",
            ));
        }
        let subject = identity.credential().claims().caller_id.as_str();
        let mut caller = self.membership(store, board, subject, profile).await?;
        if !identity.is_live() {
            return Err(ConnectError::new(
                ErrorCode::Unauthenticated,
                "external session expired",
            ));
        }
        caller.credential_until = Some(identity.session().expires_at_ms / 1000);
        Ok(caller)
    }

    fn supports_github_claims(&self) -> bool {
        self.github_verifier.is_some()
    }

    async fn caller(
        &self,
        store: &Store,
        board: &str,
        bearer: &str,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        if profile.is_some_and(|p| !valid_profile(p)) {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid principal-scoped profile",
            ));
        }
        let github = self
            .github_verifier
            .as_ref()
            .and_then(|verifier| github::payload(bearer).map(|payload| (verifier, payload)));
        let verifier: &dyn OidcVerifier = match &github {
            Some((verifier, _)) => verifier.as_ref(),
            None => self.verifier.as_ref(),
        };
        let verified = verifier
            .verify(&BearerToken::new(bearer), &self.account)
            .await
            .map_err(|_| ConnectError::new(ErrorCode::Unauthenticated, "credential verification failed"))?;
        let github = github
            .map(|(_, payload)| {
                github::identity(payload)
                    .ok_or_else(|| ConnectError::new(ErrorCode::Unauthenticated, "invalid GitHub identity claims"))
            })
            .transpose()?;
        let mut caller = self
            .membership(store, board, verified.claims().caller_id.as_str(), profile)
            .await?;
        if github.is_some() && !matches!(caller.access.principal, Principal::Workload(_)) {
            return Err(ConnectError::new(
                ErrorCode::PermissionDenied,
                "GitHub credentials require a tenant workload",
            ));
        }
        caller.access.github = github.map(Box::new);
        caller.credential_until = Some(
            verified
                .expires_at()
                .unix_seconds()
                .try_into()
                .map_err(|_| ConnectError::new(ErrorCode::Unauthenticated, "invalid credential deadline"))?,
        );
        Ok(caller)
    }

    async fn session_caller(
        &self,
        store: &Store,
        board: &str,
        session: &SessionId,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        if profile.is_some_and(|p| !valid_profile(p)) {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid principal-scoped profile",
            ));
        }
        let unauthenticated = || ConnectError::new(ErrorCode::Unauthenticated, "browser session expired or unknown");
        let sessions = match &self.sessions {
            None | Some(SessionSource::External(_)) => return Err(unauthenticated()),
            Some(SessionSource::Ready(sessions)) => sessions,
            Some(SessionSource::SignIn(sign_in)) => sign_in
                .sessions()
                .ok_or_else(|| ConnectError::new(ErrorCode::Unavailable, "browser sign-in unavailable"))?,
        };
        let identity = sessions
            .resolve(session)
            .await
            .map_err(|_| ConnectError::new(ErrorCode::Unavailable, "session store unavailable"))?
            .ok_or_else(unauthenticated)?;
        let mut caller = self.membership(store, board, &identity.caller_id, profile).await?;
        caller.credential_until = Some(identity.expires_at_ms / 1000);
        Ok(caller)
    }

    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        self.read_assignment_ids().await
    }

    async fn assignment_identity(&self, store: &Store, board: &str, id: &str) -> Result<Option<Caller>, ConnectError> {
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'|' | b'-' | b'=' | b'+'))
        {
            return Ok(None);
        }
        match self.membership(store, board, id, None).await {
            Ok(caller) => Ok(Some(caller)),
            Err(e) if e.code == ErrorCode::PermissionDenied => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn is_vercel_project_member(&self, caller: &Caller, team: &str, environment: &str) -> Result<bool> {
        let Principal::Workload(subject) = &caller.access.principal else {
            return Ok(false);
        };
        let group = vercel_projects_group(team, environment);
        Ok(self.group_member(&group, subject.as_str()).await?)
    }

    async fn recall(
        &self,
        store: &Store,
        board: &str,
        owner: &board_domain::watcher::Owner,
    ) -> anyhow::Result<Option<Caller>> {
        let now = board_runtime::handles::now()?;
        if owner.delegated_cap.is_some() && !owner.delegated_until.is_some_and(|until| until > now) {
            return Ok(None);
        }
        let subject: String = match &owner.principal {
            Principal::Person(id) | Principal::Workload(id) => id.clone().into(),
        };
        match self.membership(store, board, &subject, owner.profile.as_deref()).await {
            Ok(mut caller) if caller.access.principal == owner.principal => {
                caller.access.delegated_cap = owner.delegated_cap.clone();
                if self.github_verifier.is_some() && matches!(owner.principal, Principal::Workload(_)) {
                    caller.access.github = owner.github.clone();
                }
                caller.credential_until = owner.delegated_until;
                if owner.delegated_cap.is_some() {
                    caller.can_create_board = false;
                }
                Ok(Some(caller))
            }
            Ok(_) => Ok(None),
            Err(e) if e.code == ErrorCode::PermissionDenied => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

impl TenantAuthority {
    async fn membership(
        &self,
        store: &Store,
        board: &str,
        subject: &str,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        let account = self.account.as_str();
        if store.parent() != account {
            return Err(ConnectError::new(
                ErrorCode::PermissionDenied,
                "tenant parent does not match the Board store",
            ));
        }
        let (person, workload) = tokio::try_join!(
            self.check("board_parent", account, "person", subject),
            self.check("board_parent", account, "workload", subject)
        )?;
        let id: PrincipalId = subject
            .to_owned()
            .try_into()
            .map_err(|_| ConnectError::new(ErrorCode::Unauthenticated, "invalid principal"))?;
        let principal = match (person, workload) {
            (true, false) => Principal::Person(id),
            (false, true) => Principal::Workload(id),
            _ => {
                return Err(ConnectError::new(
                    ErrorCode::PermissionDenied,
                    "tenant membership required",
                ));
            }
        };
        let (r, p, l, m, can_create_board) = tokio::try_join!(
            self.check("board_parent", account, "read", subject),
            self.check("board_parent", account, "post", subject),
            self.check("board_parent", account, "label", subject),
            self.check("board_parent", account, "manage", subject),
            self.check("board_parent", account, "create_board", subject)
        )?;
        let role_cap = [
            (r, Permission::Read),
            (r, Permission::React),
            (p, Permission::Post),
            (l, Permission::Label),
            (m, Permission::Manage),
        ]
        .into_iter()
        .filter_map(|(ok, perm)| ok.then_some(perm))
        .collect();
        let state = if board.is_empty() {
            Default::default()
        } else {
            store
                .board_state(board)
                .await
                .map_err(|_| ConnectError::new(ErrorCode::Unavailable, "board lookup failed"))?
        };
        let candidates: BTreeSet<_> = state.grantees().filter_map(Grantee::membership_group).collect();
        let mut groups = BTreeSet::new();
        for name in candidates {
            if self.group_member(&name, subject).await? {
                groups.insert(name.into_owned());
            }
        }
        Ok(Caller {
            profile_details: None,
            credential_until: None,
            access: AccessContext {
                principal,
                groups,
                role_cap,
                delegated_cap: None,
                github: None,
            },
            can_create_board,
            profile: profile.map(str::to_owned),
        })
    }
}

mod audiences;
mod directory;
mod spicedb;
