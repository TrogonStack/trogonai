use super::*;
use crate::console::oauth::{Enrollment, EnrollmentIntent};
use async_nats::jetstream::kv;
use serde::Deserialize;
use tokio::sync::{Mutex, oneshot};
use trogon_secrets_service::chatgpt::{
    Error, Grant, Registration,
    enrollment::{Account, AccountScope, Intent},
};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Slot {
    Personal,
    Work,
}

impl Slot {
    pub(super) fn profile(self) -> &'static str {
        match self {
            Self::Personal => "default",
            Self::Work => "work",
        }
    }
}

struct Service {
    slot: Slot,
    person: SubjectPrincipal,
    account: Account,
    result: Mutex<Option<oneshot::Sender<Result<Grant, Error>>>>,
}

#[async_trait::async_trait]
impl Enrollment for Service {
    async fn start(
        &self,
        person: &SubjectPrincipal,
        slot: &str,
        intent: EnrollmentIntent,
        binding: [u8; 32],
    ) -> Result<String, StatusCode> {
        if person != &self.person || slot != self.slot.profile() {
            return Err(StatusCode::FORBIDDEN);
        }
        let guard = self.result.lock().await;
        if guard.is_none() {
            return Err(StatusCode::CONFLICT);
        }
        let intent = match intent {
            EnrollmentIntent::Register => Intent::Register,
            EnrollmentIntent::Reconnect => Intent::Reconnect,
        };
        self.account.begin(binding, intent).await.map_err(|error| match error {
            Error::Callback | Error::RegistrationRequired | Error::AlreadyRegistered => StatusCode::CONFLICT,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        })
    }

    async fn finish(&self, person: &SubjectPrincipal, binding: [u8; 32], receipt: &str) -> Result<(), StatusCode> {
        if person != &self.person {
            return Err(StatusCode::FORBIDDEN);
        }
        let mut result = self.result.lock().await;
        let grant = self.account.finish(binding, receipt).await;
        if matches!(grant, Err(Error::Callback)) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let allowed = grant.is_ok();
        result
            .take()
            .ok_or(StatusCode::CONFLICT)?
            .send(grant)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        allowed.then_some(()).ok_or(StatusCode::FORBIDDEN)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Installation {
    slot: Slot,
    organization: String,
    environment: String,
    host_id: String,
    display_name: String,
    registration: Option<Registration>,
}

impl Installation {
    fn account(&self, store: kv::Store, stack: &Stack, provider: ChatGpt, origin: &str) -> Account {
        Account::new(
            store,
            AccountScope {
                organization: &self.organization,
                environment: &self.environment,
                tenant: stack.tenant.as_str(),
                project: "project",
                owner: stack.person.principal_id().as_str(),
                slot: self.slot.profile(),
            },
            provider,
            self.host_id.clone(),
            self.display_name.clone(),
            origin.to_owned(),
        )
        .unwrap()
    }
}

async fn simulate(web: &Web, stack: &Stack, fixture: &issuer::Provider) {
    let owner = web.login(&stack.issuer, "owner.example").await;
    let other = web.login(&stack.issuer, "other.example").await;
    let second = web.login(&stack.issuer, "owner.example").await;
    let connect = || web.post("/auth/provider/connect", &owner);
    for invalid in [
        "slot=default",
        "intent=register",
        "slot=default&intent=other",
        "slot=default&intent=register&intent=reconnect",
        "slot=default&slot=work&intent=register",
    ] {
        let response = connect()
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(invalid)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!response.headers().contains_key(header::LOCATION));
    }
    let missing = connect()
        .form(&[("slot", "default"), ("intent", "reconnect")])
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::CONFLICT);
    assert!(!missing.headers().contains_key(header::LOCATION));
    let begin = |cookie: &str, slot: &str| {
        web.post("/auth/provider/connect", cookie)
            .form(&[("slot", slot), ("intent", "register")])
    };
    assert_eq!(
        begin(&other, "default").send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        begin(&owner, "work").send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let start = begin(&owner, "default").send().await.unwrap();
    assert_eq!(start.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        begin(&owner, "default").send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let http = transport().https_only(false).build().unwrap();
    let hop = |reply: &reqwest::Response| {
        let url = Url::parse(reply.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        http.get(url)
    };
    let authorization = hop(&start).send().await.unwrap();
    assert_eq!(authorization.status(), StatusCode::SEE_OTHER);
    let malformed = hop(&authorization)
        .query(&[("state", "duplicate")])
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    let returned = hop(&authorization).send().await.unwrap();
    assert_eq!(returned.status(), StatusCode::SEE_OTHER);
    let url = returned.headers()[header::LOCATION].to_str().unwrap();
    assert!(url.starts_with(&format!("{}/auth/provider/callback?receipt=", web.origin)));
    assert!(!url.contains('&'));
    let finish = |cookie: &str| web.http.get(url).header(header::COOKIE, cookie);
    for (cookie, code) in [
        ("other=1", StatusCode::BAD_REQUEST),
        (&other, StatusCode::FORBIDDEN),
        (&second, StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(finish(cookie).send().await.unwrap().status(), code);
    }
    fixture.check(0, 0);
    let response = finish(&owner).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[header::LOCATION],
        "/provider-settings?oauth=returned"
    );
    assert_eq!(finish(&owner).send().await.unwrap().status(), StatusCode::BAD_REQUEST);
    fixture.check(1, 0);
}

pub(super) async fn authorize(
    stack: &Stack,
    provider: ChatGpt,
    fixture: Option<&issuer::Provider>,
) -> (Grant, &'static str) {
    let installation = if fixture.is_some() {
        Installation {
            slot: Slot::Personal,
            host_id: uuid::Uuid::new_v4().urn().to_string(),
            display_name: "TrogonAI Local".into(),
            organization: "trogonai".into(),
            environment: "local".into(),
            registration: None,
        }
    } else {
        live_tests::installation(None).await
    };
    let https = free_port().await;
    let origin = format!("https://localhost:{https}");
    let store = stack
        .js
        .create_key_value(kv::Config {
            bucket: "CHATGPT_REGISTRATIONS".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let account = installation.account(store.clone(), stack, provider.clone(), &origin);
    if let Some(saved) = &installation.registration {
        account.pin(saved).await.unwrap();
    }
    let (send, result) = oneshot::channel();
    let service = Arc::new(Service {
        slot: installation.slot,
        person: stack.person.clone(),
        account,
        result: Mutex::new(Some(send)),
    });
    let mut app = stack.console(https, free_port().await).await;
    app.oauth.as_mut().unwrap().enrollment = Some(service);
    let sessions = app.sessions.clone();
    let mut routes = router(app, None, stack.relay());
    if fixture.is_none() {
        routes = live_tests::launch_page(
            routes,
            complete(
                &stack.issuer,
                &sessions,
                "owner.example",
                Proof::Signed,
                Some("select_account"),
            )
            .await
            .unwrap(),
            installation.slot,
            installation.registration.is_some(),
        );
    }
    let (web, server) = serve(routes, https).await;
    if let Some(fixture) = fixture {
        simulate(&web, stack, fixture).await;
    } else {
        live_tests::open(&origin).await;
    }
    let outcome = wait_for_return(result, Duration::from_secs(295)).await;
    if let Err(error) = &outcome {
        eprintln!("ChatGPT authorization ended with {}", error.outcome());
    }
    let registration = installation
        .account(store, stack, provider, &origin)
        .registration()
        .await
        .unwrap();
    if let Ok(grant) = &outcome {
        assert!(registration.as_ref() == Some(&grant.registration));
        if fixture.is_none() && installation.registration.is_none() {
            let saved = live_tests::installation(Some((&installation.host_id, &grant.registration))).await;
            assert!(saved.registration == registration);
        }
    }
    web.stop().await;
    server.abort();
    (
        outcome.expect("provider authorization did not complete"),
        installation.slot.profile(),
    )
}

async fn wait_for_return(result: oneshot::Receiver<Result<Grant, Error>>, deadline: Duration) -> Result<Grant, Error> {
    tokio::time::timeout(deadline, result)
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Configuration)?
}

#[tokio::test]
async fn missing_browser_return_is_not_a_workspace_refusal() {
    let (_send, result) = oneshot::channel();
    assert!(matches!(
        wait_for_return(result, Duration::ZERO).await,
        Err(Error::Timeout)
    ));
    let (send, result) = oneshot::channel();
    assert!(send.send(Err(Error::WorkspaceScopeDenied)).is_ok());
    assert!(matches!(
        wait_for_return(result, Duration::from_secs(1)).await,
        Err(Error::WorkspaceScopeDenied)
    ));
}
