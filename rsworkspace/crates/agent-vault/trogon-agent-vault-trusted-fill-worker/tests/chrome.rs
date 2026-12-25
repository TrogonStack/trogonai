//! The worker against a real headless Chrome and a local login page.
//!
//! Opt in with `TROGONAI_REQUIRE_CHROME=1`: the test then fails when Chrome is
//! missing. Without it the test prints why it skipped and passes. Set
//! `TROGONAI_CHROME` to a Chrome binary to override the search.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::{FakePasswords, PASSWORD, USERNAME};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use trogon_agent_vault_trusted_fill_worker::TrustedFillWorker;
use trogon_agent_vault_trusted_fill_worker::cdp::CdpClient;
use trogon_agent_vault_trusted_fill_worker::directory::TemplateDirectory;
use trogon_agent_vault_trusted_fill_worker::driver::FillConfig;
use trogon_std::env::{ReadEnv as _, SystemEnv};
use trogonai_proto::agent_vault::TrustedFillReplyCase;
use trogonai_proto::agent_vault::TrustedFillRequestCase;
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;
use trogonai_proto::agent_vault::types_v1alpha1::VaultUseFailureReason;

const LOGIN_PAGE: &str = r#"<!doctype html><html><body>
<form method="post" action="/login">
<input type="text" name="user" autocomplete="off">
<input type="password" name="pass" autocomplete="off">
<button type="submit">Sign in</button>
</form></body></html>"#;

const CONTACT_PAGE: &str = r#"<!doctype html><html><body>
<form method="post" action="/contact">
<input type="text" name="n" autocomplete="name">
<input type="email" name="e" autocomplete="email">
<input type="tel" name="t" autocomplete="tel">
<input type="text" name="l1" autocomplete="address-line1">
<input type="text" name="l2" autocomplete="address-line2">
<input type="text" name="city" autocomplete="address-level2">
<input type="text" name="region" autocomplete="address-level1">
<input type="text" name="zip" autocomplete="postal-code">
<input type="text" name="country" autocomplete="country">
<input type="text" name="other" autocomplete="off">
<button type="submit">Send</button>
</form></body></html>"#;

const ACCOUNT_PAGE: &str = "<!doctype html><html><body><h1>Welcome</h1></body></html>";

/// What the login page's server saw.
#[derive(Default)]
struct Seen {
    logins: Vec<(String, String)>,
    /// The name, email, tel, address line 1 and 2, city, region, postal code,
    /// country and the unmarked field of each contact post.
    contacts: Vec<[String; 10]>,
}

fn chrome_binary() -> Option<PathBuf> {
    if let Ok(path) = SystemEnv.var("TROGONAI_CHROME") {
        return Some(PathBuf::from(path));
    }
    [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|path| path.exists())
}

fn form_value(body: &str, name: &str) -> String {
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| {
            url::form_urlencoded::parse(format!("v={value}").as_bytes())
                .next()
                .unwrap()
                .1
                .into_owned()
        })
        .unwrap_or_default()
}

async fn serve_connection(mut stream: TcpStream, seen: Arc<Mutex<Seen>>) {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head, mut body) = loop {
        let Ok(read) = stream.read(&mut chunk).await else {
            return;
        };
        if read == 0 {
            return;
        }
        data.extend_from_slice(&chunk[..read]);
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break (
                String::from_utf8_lossy(&data[..end]).into_owned(),
                data[end + 4..].to_vec(),
            );
        }
    };
    let length = head
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    while body.len() < length {
        let Ok(read) = stream.read(&mut chunk).await else {
            return;
        };
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    let request_line = head.lines().next().unwrap_or_default().to_owned();
    let response = if request_line.starts_with("POST /login") {
        let body = String::from_utf8_lossy(&body).into_owned();
        let (user, pass) = (form_value(&body, "user"), form_value(&body, "pass"));
        let accepted = user == USERNAME && pass == PASSWORD;
        seen.lock().unwrap().logins.push((user, pass));
        if accepted {
            "HTTP/1.1 303 See Other\r\nLocation: /account\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
        } else {
            page(LOGIN_PAGE)
        }
    } else if request_line.starts_with("POST /contact") {
        let body = String::from_utf8_lossy(&body).into_owned();
        let fields = ["n", "e", "t", "l1", "l2", "city", "region", "zip", "country", "other"]
            .map(|name| form_value(&body, name));
        seen.lock().unwrap().contacts.push(fields);
        page(ACCOUNT_PAGE)
    } else if request_line.starts_with("GET /contact") {
        page(CONTACT_PAGE)
    } else if request_line.starts_with("GET /account") {
        page(ACCOUNT_PAGE)
    } else if request_line.starts_with("GET /login") {
        page(LOGIN_PAGE)
    } else {
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
    };
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

fn page(html: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
        html.len()
    )
}

struct Chrome {
    child: std::process::Child,
    port: u16,
    _profile: tempfile::TempDir,
}

impl Drop for Chrome {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn launch(binary: &PathBuf) -> Chrome {
    let profile = tempfile::tempdir().unwrap();
    let child = std::process::Command::new(binary)
        .args([
            "--headless=new",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-gpu",
            "--disable-extensions",
            "--password-store=basic",
            "--use-mock-keychain",
            "about:blank",
        ])
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start Chrome");
    let mut chrome = Chrome {
        child,
        port: 0,
        _profile: profile,
    };
    let active = chrome._profile.path().join("DevToolsActivePort");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(text) = std::fs::read_to_string(&active)
            && let Some(port) = text.lines().next().and_then(|line| line.parse().ok())
        {
            chrome.port = port;
            return chrome;
        }
        assert!(Instant::now() < deadline, "Chrome did not open its DevTools port");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn first_page_id(port: u16) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(response) = reqwest::get(format!("http://127.0.0.1:{port}/json/list")).await
            && let Ok(targets) = response.json::<Vec<Value>>().await
            && let Some(id) = targets
                .iter()
                .find(|t| t["type"] == "page")
                .and_then(|t| t["id"].as_str())
        {
            return id.to_owned();
        }
        assert!(Instant::now() < deadline, "Chrome has no page");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Opens `url` in the page and waits for the document to finish loading.
async fn open(chrome_port: u16, page: &str, url: &str) {
    let mut cdp = CdpClient::connect(
        &format!("ws://127.0.0.1:{chrome_port}/devtools/page/{page}"),
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    cdp.call("Page.navigate", json!({ "url": url })).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let state = cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": "location.href + ' ' + document.readyState", "returnByValue": true }),
            )
            .await
            .unwrap();
        let state = state["result"]["value"].as_str().unwrap_or_default().to_owned();
        if state.starts_with(url) && state.ends_with("complete") {
            break;
        }
        assert!(Instant::now() < deadline, "the page did not load: {state}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    cdp.close().await;
}

fn request(origin: &str, key: &str, session: &str) -> proto::TrustedFillRequest {
    proto::TrustedFillRequest {
        action: Some(TrustedFillRequestCase::SignIn(Box::new(
            proto::TrustedFillSignInRequest {
                secret_ref: "vault-item/abc".into(),
                username: USERNAME.into(),
                website: "127.0.0.1".into(),
                session_id: session.into(),
                idempotency_key: key.into(),
                secret_version: 1,
                allowed_origin: Some(origin.into()),
            },
        ))),
    }
}

#[tokio::test]
async fn a_real_chrome_is_filled_and_signed_in() {
    let required = SystemEnv.var("TROGONAI_REQUIRE_CHROME").is_ok_and(|v| v == "1");
    let Some(binary) = chrome_binary() else {
        assert!(
            !required,
            "TROGONAI_REQUIRE_CHROME=1 but no Chrome was found (set TROGONAI_CHROME)"
        );
        eprintln!("skipped: no Chrome found; set TROGONAI_REQUIRE_CHROME=1 to require it");
        return;
    };
    if !required {
        eprintln!("skipped: set TROGONAI_REQUIRE_CHROME=1 to run against a real Chrome");
        return;
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site_port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let accepting = seen.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve_connection(stream, accepting.clone()));
        }
    });
    let origin = format!("http://127.0.0.1:{site_port}");

    let chrome = launch(&binary).await;
    let page = first_page_id(chrome.port).await;
    let directory =
        TemplateDirectory::new(format!("ws://127.0.0.1:{}/devtools/page/{{session}}", chrome.port)).unwrap();
    let config = FillConfig {
        settle_timeout: Duration::from_secs(8),
        ..FillConfig::default()
    };
    let worker = TrustedFillWorker::new(
        Arc::new(directory),
        Arc::new(FakePasswords::holding(PASSWORD)),
        config.clone(),
        support::memory_ledger(),
    );

    // The page is on the allowed origin: the form is filled and submitted.
    open(chrome.port, &page, &format!("{origin}/login")).await;
    let reply = worker.execute(request(&origin, "real-1", &page)).await;
    assert!(
        matches!(reply.outcome, Some(TrustedFillReplyCase::Done(_))),
        "{reply:?}"
    );
    assert_eq!(
        seen.lock().unwrap().logins,
        [(USERNAME.to_owned(), PASSWORD.to_owned())],
        "the site received the username and the password"
    );

    // A repeat with the same key types nothing more.
    let again = worker.execute(request(&origin, "real-1", &page)).await;
    assert!(matches!(again.outcome, Some(TrustedFillReplyCase::Done(_))));
    assert_eq!(seen.lock().unwrap().logins.len(), 1);

    // The same page asked to fill for another origin is refused, nothing typed.
    open(chrome.port, &page, &format!("{origin}/login")).await;
    let wrong = worker.execute(request("http://127.0.0.1:1", "real-2", &page)).await;
    let Some(TrustedFillReplyCase::Failed(failed)) = wrong.outcome else {
        panic!("expected a refusal");
    };
    assert_eq!(
        failed.reason.as_known(),
        Some(VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE)
    );
    assert_eq!(
        seen.lock().unwrap().logins.len(),
        1,
        "nothing was typed on the wrong origin"
    );

    // A password the site rejects leaves the form up.
    let rejecting = TrustedFillWorker::new(
        Arc::new(TemplateDirectory::new(format!("ws://127.0.0.1:{}/devtools/page/{{session}}", chrome.port)).unwrap()),
        Arc::new(FakePasswords::holding("not-the-password")),
        FillConfig {
            settle_timeout: Duration::from_secs(3),
            ..config
        },
        support::memory_ledger(),
    );
    open(chrome.port, &page, &format!("{origin}/login")).await;
    let rejected = rejecting.execute(request(&origin, "real-3", &page)).await;
    let Some(TrustedFillReplyCase::Failed(failed)) = rejected.outcome else {
        panic!("expected a rejection");
    };
    assert_eq!(
        failed.reason.as_known(),
        Some(VaultUseFailureReason::VAULT_USE_FAILURE_REASON_CREDENTIALS_REJECTED)
    );
    assert_eq!(seen.lock().unwrap().logins.len(), 2);

    // A contact form: each value lands in the field marked for it, and the
    // form is posted only when asked.
    let contact_url = format!("{origin}/contact");
    open(chrome.port, &page, &contact_url).await;
    let reply = worker
        .execute(support::contact_request("real-c1", &page, &origin, false))
        .await;
    assert!(
        matches!(reply.outcome, Some(TrustedFillReplyCase::Done(_))),
        "{reply:?}"
    );
    assert!(seen.lock().unwrap().contacts.is_empty(), "no submit unless asked");
    open(chrome.port, &page, &contact_url).await;
    let reply = worker
        .execute(support::contact_request("real-c2", &page, &origin, true))
        .await;
    assert!(
        matches!(reply.outcome, Some(TrustedFillReplyCase::Done(_))),
        "{reply:?}"
    );
    // Enter is not waited on: the post reaches the site a moment later.
    let deadline = Instant::now() + Duration::from_secs(10);
    while seen.lock().unwrap().contacts.is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let contacts = seen.lock().unwrap().contacts.clone();
    assert_eq!(
        contacts,
        [[
            support::FULL_NAME.to_owned(),
            support::EMAIL.to_owned(),
            support::PHONE.to_owned(),
            support::LINE1.to_owned(),
            support::LINE2.to_owned(),
            support::CITY.to_owned(),
            support::REGION.to_owned(),
            support::POSTAL_CODE.to_owned(),
            support::COUNTRY.to_owned(),
            String::new(),
        ]],
        "the site received each value in its own field and nothing else"
    );

    // The same form on the wrong origin is refused and nothing is typed.
    open(chrome.port, &page, &contact_url).await;
    let wrong = worker
        .execute(support::contact_request("real-c3", &page, "http://127.0.0.1:1", true))
        .await;
    assert!(matches!(wrong.outcome, Some(TrustedFillReplyCase::Failed(_))));
    assert_eq!(seen.lock().unwrap().contacts.len(), 1);
}
