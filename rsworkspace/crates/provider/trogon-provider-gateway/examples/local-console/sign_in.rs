//! Tenant admission for the operator provisioned alongside this installation.
//! Only the operator can manage connections. Worker admission is independent.
use super::*;
use crate::constants::{BAD, DOWN};
use a2a_auth_callout::{
    TenantAdmission, TenantAdmissionDecision, TenantAdmissionRequest, TenantMembership, TenantMemberships,
    credentials::oidc::OidcIssuerUrl, jwt::ExternalSubject,
};
use trogon_provider_gateway::console_identity::ConsoleIdentity;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    issuer: String,
    origin: String,
    subject: String,
}

pub struct SignIn {
    pub operator: SubjectPrincipal,
    tenant: a2a_auth_callout::TenantAccount,
    members: TenantMemberships,
    login: ConsoleIdentity,
}

pub struct Access<'a> {
    login: &'a ConsoleIdentity,
    headers: &'a HeaderMap,
    pub binding: Binding,
}

impl Access<'_> {
    pub fn lifetime(&self) -> Result<Duration, Code> {
        self.login.remaining(self.headers).ok_or(Code::UNAUTHORIZED)
    }
}

impl Settings {
    fn membership(&self, origin: &str, tenant: &TenantAccount) -> Result<TenantMembership, ()> {
        let issuer = OidcIssuerUrl::parse(&self.issuer).map_err(|_| ())?;
        let url = url::Url::parse(&self.issuer).map_err(|_| ())?;
        if self.origin != origin
            || url.host_str() != Some("login.localhost")
            || url.path() != "/realms/trogonai"
            || url.port().is_none()
            || uuid::Uuid::parse_str(&self.subject).map_err(|_| ())?.to_string() != self.subject
        {
            return Err(());
        }
        TenantMembership::for_oidc_subject(
            a2a_auth_callout::TenantAccount::parse(tenant.as_str()).map_err(|_| ())?,
            &issuer,
            &ExternalSubject::new(self.subject.as_str()).map_err(|_| ())?,
        )
        .map_err(|_| ())
    }
}

impl SignIn {
    pub async fn open(origin: &str, tenant: &TenantAccount) -> Result<Self, ()> {
        let settings: Settings = serde_json::from_slice(
            &tokio::fs::read("/run/console-issuer/owner.json")
                .await
                .map_err(|_| ())?,
        )
        .map_err(|_| ())?;
        let member = settings.membership(origin, tenant)?;
        let ca = tokio::fs::read("/run/console-issuer/ca.pem").await.map_err(|_| ())?;
        let login = ConsoleIdentity::discover(
            &settings.issuer,
            "trogonai-console",
            origin,
            tenant,
            &settings.subject,
            Some(&ca),
        )
        .await
        .map_err(|_| terminal::error("Console OIDC discovery failed."))?;
        Self::new(member, login)
    }

    fn new(member: TenantMembership, login: ConsoleIdentity) -> Result<Self, ()> {
        Ok(Self {
            operator: member.principal().clone(),
            tenant: member.tenant().clone(),
            members: TenantMemberships::new([member]).map_err(|_| ())?,
            login,
        })
    }

    pub fn issuer(&self) -> &str {
        self.login.issuer()
    }

    #[cfg(test)]
    pub fn for_test(tenant: &TenantAccount, subject: &str, login: ConsoleIdentity) -> Result<Self, ()> {
        let member = TenantMembership::for_oidc_subject(
            a2a_auth_callout::TenantAccount::parse(tenant.as_str()).map_err(|_| ())?,
            &OidcIssuerUrl::parse(login.issuer()).map_err(|_| ())?,
            &ExternalSubject::new(subject).map_err(|_| ())?,
        )
        .map_err(|_| ())?;
        Self::new(member, login)
    }

    pub async fn authorize<'a>(&'a self, headers: &'a HeaderMap) -> Result<Access<'a>, Code> {
        let person = self.login.authenticate(headers).ok_or(Code::UNAUTHORIZED)?;
        let decision = self
            .members
            .authorize(TenantAdmissionRequest::new(&self.tenant, &person))
            .await
            .map_err(|_| DOWN)?;
        if decision != TenantAdmissionDecision::Permit || person != self.operator {
            return Err(Code::FORBIDDEN);
        }
        let binding = self.login.binding(headers).ok_or(Code::UNAUTHORIZED)?;
        Ok(Access {
            login: &self.login,
            headers,
            binding,
        })
    }

    pub async fn handle(&self, host: &Host, path: &str, headers: &HeaderMap, form: &Form) -> Reply {
        match path {
            "/auth/login" => {
                form.only(&["prompt"])?;
                if !matches!(form.get("prompt"), None | Some("login")) {
                    return Err(BAD);
                }
            }
            "/auth/callback" => form.only(&["code", "state"])?,
            _ => form.only(&[])?,
        }
        // A new login or logout invalidates the Console session. Discard any
        // unfinished provider consent and its slot lease with that session.
        let previous = matches!(path, "/auth/login" | "/auth/logout")
            .then(|| self.login.binding(headers))
            .flatten();
        let response = match path {
            "/auth/login" => {
                let (cookie, mut url) = self.login.begin(headers).ok_or(DOWN)?;
                if form.get("prompt").is_some() {
                    url.query_pairs_mut().append_pair("prompt", "login");
                }
                ([(header::SET_COOKIE, cookie)], Redirect::to(url.as_str())).into_response()
            }
            "/auth/callback" => {
                let cookie = self
                    .login
                    .finish(headers, form.get("code").ok_or(BAD)?, form.get("state").ok_or(BAD)?)
                    .await
                    .map_err(|_| Code::FORBIDDEN)?;
                (
                    [(header::SET_COOKIE, cookie)],
                    Redirect::to("/provider-settings?view=personal"),
                )
                    .into_response()
            }
            "/auth/logout" => (Code::NO_CONTENT, [(header::SET_COOKIE, self.login.logout(headers))]).into_response(),
            "/auth/session" => {
                let seconds = self.authorize(headers).await?.lifetime()?.as_secs();
                (Code::NO_CONTENT, [("x-trogonai-session-seconds", seconds.to_string())]).into_response()
            }
            _ => return Err(BAD),
        };
        if let Some(binding) = previous {
            host.sessions.lock().await.remove(&binding);
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn owner_membership_is_bound_to_the_installation_issuer_tenant_and_subject() {
        let tenant = || TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
        let first = tenant();
        let origin = "https://localhost:8444";
        let mut cfg = Settings {
            issuer: "https://login.localhost:18447/realms/trogonai".into(),
            origin: origin.into(),
            subject: uuid::Uuid::new_v4().to_string(),
        };
        let owner = cfg.membership(origin, &first).unwrap();
        let members = TenantMemberships::new([owner.clone()]).unwrap();
        assert!(cfg.membership("https://localhost:9444", &first).is_err());
        let mut denied = vec![cfg.membership(origin, &tenant()).unwrap()];
        cfg.issuer = "https://login.localhost:19447/realms/trogonai".into();
        denied.push(cfg.membership(origin, &first).unwrap());
        cfg.issuer = "https://login.localhost:18447/realms/trogonai".into();
        cfg.subject = uuid::Uuid::new_v4().to_string();
        denied.push(cfg.membership(origin, &first).unwrap());
        for member in denied {
            let decision = members
                .authorize(TenantAdmissionRequest::new(owner.tenant(), member.principal()))
                .await;
            assert_eq!(decision.unwrap(), TenantAdmissionDecision::Deny);
        }
        cfg.issuer = "https://other.example:18447/realms/trogonai".into();
        assert!(cfg.membership(origin, &first).is_err());
    }
}
