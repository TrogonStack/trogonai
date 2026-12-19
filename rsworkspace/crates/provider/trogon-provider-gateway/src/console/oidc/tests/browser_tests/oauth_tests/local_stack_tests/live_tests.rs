//! Opt-in, single-user local acceptance only. Never copy a running Console session.
use super::*;
use axum::{
    middleware,
    response::{Html, IntoResponse},
};
use std::sync::atomic::{AtomicBool, Ordering};
use trogon_secrets_service::chatgpt::Registration;

const PAGE: &str = r#"<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Local Console | {{slot}}</title>
<style>
body{font:17px/1.55 system-ui,sans-serif;background:#f5f5f2;color:#202825;margin:0}
main{max-width:30rem;margin:14vh auto;padding:2rem}h1{font-size:2rem;line-height:1.2}
small{font-weight:600;color:#426656}button{font:inherit;font-weight:600;cursor:pointer;
background:#174838;color:white;padding:.7rem 1.2rem;border:0;border-radius:.6rem}
button:hover{background:#21614c}p{margin:1.5rem 0}
</style>
<main><small>Local Console / {{slot}}</small><h1>Connect to ChatGPT</h1>
<p>{{instructions}} This check verifies your identity and requests the model list once. It sends no prompt.</p>
<form method="post" action="/auth/provider/connect">
<input type="hidden" name="slot" value="{{profile}}">
<input type="hidden" name="intent" value="{{intent}}">
<button>Continue with ChatGPT</button></form>
<p>The temporary backend shuts down after the check. Your local registration stays available.</p></main></html>"#;

pub(super) async fn installation(save: Option<(&str, &Registration)>) -> enroll_tests::Installation {
    let app = std::path::PathBuf::from(SystemEnv.var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("../../../../tsworkspace/apps/console");
    let mut process = Command::new("node")
        .current_dir(app)
        .arg("src/server/integration-registration.ts")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let data = serde_json::to_vec(&save).unwrap();
    process.stdin.take().unwrap().write_all(&data).await.unwrap();
    let output = process.wait_with_output().await.unwrap();
    assert!(output.status.success(), "cannot access local registration");
    serde_json::from_slice(&output.stdout).unwrap()
}

// This short-lived router has no gateway account or signed-in browser at
// startup. Permit one local navigation to establish a disposable test owner.
pub(super) fn launch_page(
    routes: Router,
    sessions: Sessions,
    person: SubjectPrincipal,
    slot: enroll_tests::Slot,
    registered: bool,
) -> Router {
    let label = match slot {
        enroll_tests::Slot::Personal => "Personal",
        enroll_tests::Slot::Work => "Work",
    };
    let instructions = if registered {
        "Select the original account for this saved registration. OpenAI binds each registration to a single workspace."
    } else {
        "Approving creates a new registration for this account. Your other registrations stay unchanged."
    };
    let page = PAGE
        .replace("{{slot}}", label)
        .replace("{{profile}}", slot.profile())
        .replace("{{intent}}", if registered { "reconnect" } else { "register" })
        .replace("{{instructions}}", instructions);
    let launched = Arc::new(AtomicBool::new(false));
    routes.layer(middleware::from_fn(move |request: Request<Body>, next: middleware::Next| {
        let sessions = sessions.clone();
        let person = person.clone();
        let launched = launched.clone();
        let page = page.clone();
        async move {
            let launch = request.method() == "GET" && request.uri().query() == Some("local-consent")
                && request.uri().path() == "/auth/provider/callback";
            if launch {
                if launched.swap(true,Ordering::SeqCst) {
                    return StatusCode::GONE.into_response();
                }
                return test_owner(sessions,person,page);
            }
            let finish = request.uri().query().is_some_and(|q| q.starts_with("receipt="));
            let response = next.run(request).await;
            if finish && response.status() == StatusCode::FORBIDDEN {
                return (StatusCode::FORBIDDEN, [(header::CACHE_CONTROL,"no-store")],
                    "ChatGPT sign-in was not completed. Check the local Console output for the reason. Your previous registration was preserved.").into_response();
            }
            if finish && response.status() == StatusCode::SEE_OTHER {
                return ([(header::CACHE_CONTROL,"no-store"), (header::REFERRER_POLICY,"no-referrer")],
                    "ChatGPT identity verified. You can close this window. The local check will test model discovery.").into_response();
            }
            response
        }
    }))
}

fn test_owner(sessions: Sessions, person: SubjectPrincipal, page: String) -> Response {
    let login = sessions.begin(&HeaderMap::new()).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        login
            .cookie
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .parse()
            .unwrap(),
    );
    let pending = sessions.consume(&headers, &login.state).unwrap();
    let cookie = sessions
        .establish(pending, person, SystemTime::now() + Duration::from_secs(300))
        .unwrap();
    (
        [
            (header::SET_COOKIE, cookie),
            (header::CACHE_CONTROL, "no-store".parse().unwrap()),
        ],
        Html(page),
    )
        .into_response()
}

pub(super) async fn open(origin: &str) {
    let url = format!("{origin}/auth/provider/callback?local-consent");
    eprintln!("Waiting for browser approval at {url}");
    #[cfg(target_os = "macos")]
    assert!(Command::new("open").arg(url).status().await.unwrap().success());
}

#[tokio::test]
async fn explicit_registration_form_matches_workspace_and_saved_state() {
    for (slot, profile) in [
        (enroll_tests::Slot::Work, "work"),
        (enroll_tests::Slot::Personal, "default"),
    ] {
        for (registered, intent) in [(false, "register"), (true, "reconnect")] {
            let routes = launch_page(
                Router::new(),
                Sessions::default(),
                SubjectPrincipal::from_tokens("person", "alice").unwrap(),
                slot,
                registered,
            );
            let request = Request::get("/auth/provider/callback?local-consent")
                .body(Body::empty())
                .unwrap();
            let response = routes.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = to_bytes(response.into_body(), 8192).await.unwrap();
            let page = std::str::from_utf8(&body).unwrap();
            assert!(page.contains(&format!(r#"name="slot" value="{profile}""#)));
            assert!(page.contains(&format!(r#"name="intent" value="{intent}""#)));
        }
    }
}
