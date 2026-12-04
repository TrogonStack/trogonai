use std::time::Duration;

use channel_acp_port::{BotToken, one_line};
use channel_downloader::{FetchError, FetchFile, MediaFile};
use trogon_channel::{Attachment, AttachmentKind, MimeType, PlatformRef};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{SlackFetchError, SlackFiles};

const FILE_PATH: &str = "/files-pri/T1-F0FILE/download/report.pdf";

fn pdf(source: String) -> MediaFile {
    MediaFile {
        attachment: Attachment {
            kind: AttachmentKind::Document,
            mime: MimeType::new("application/pdf").expect("mime"),
            size: None,
            platform_ref: PlatformRef::new("F0FILE").expect("ref"),
        },
        source,
    }
}

/// Slack's file host, serving the file only to a request with the bot token.
async fn slack(response: ResponseTemplate) -> (MockServer, MediaFile) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(FILE_PATH))
        .and(header("authorization", "Bearer xoxb-secret"))
        .respond_with(response)
        .mount(&server)
        .await;
    let file = pdf(format!("{}{FILE_PATH}", server.uri()));
    (server, file)
}

fn files(server: &MockServer) -> SlackFiles {
    let token = BotToken::new("xoxb-secret").expect("token");
    SlackFiles::new(Duration::from_secs(5), token, &server.uri()).expect("client")
}

#[tokio::test]
async fn a_file_within_the_limit_is_fetched_with_the_bot_token() {
    let (server, file) = slack(ResponseTemplate::new(200).set_body_bytes(b"%PDF-1.7".to_vec())).await;
    assert_eq!(files(&server).fetch(&file, 8).await.expect("fetched"), b"%PDF-1.7");
}

#[tokio::test]
async fn a_file_over_the_limit_is_refused() {
    let (server, file) = slack(ResponseTemplate::new(200).set_body_bytes(vec![0_u8; 64])).await;
    let declared = files(&server).fetch(&file, 10).await;
    assert!(
        matches!(declared, Err(FetchError::TooLarge { size: 64, max: 10 })),
        "{declared:?}"
    );
}

/// A token that may not read the file, or a file that was deleted, is refused
/// for good; a rate limit carries its wait; a failing server is worth another
/// try.
#[tokio::test]
async fn statuses_are_sorted_by_whether_asking_again_could_help() {
    for status in [401, 403, 404, 410] {
        let (server, file) = slack(ResponseTemplate::new(status)).await;
        let refused = files(&server).fetch(&file, 10).await;
        assert!(
            matches!(&refused, Err(FetchError::Refused(SlackFetchError::Status(s))) if s.as_u16() == status),
            "{status}: {refused:?}"
        );
    }

    let (server, file) = slack(ResponseTemplate::new(429).insert_header("retry-after", "7")).await;
    let limited = files(&server).fetch(&file, 10).await;
    assert!(
        matches!(limited, Err(FetchError::Transient { retry_after: Some(wait), .. }) if wait == Duration::from_secs(7)),
        "{limited:?}"
    );

    let (server, file) = slack(ResponseTemplate::new(503)).await;
    let failing = files(&server).fetch(&file, 10).await;
    assert!(
        matches!(failing, Err(FetchError::Transient { retry_after: None, .. })),
        "{failing:?}"
    );
}

/// Without files:read, Slack answers a file's URL with its sign-in page as a
/// success. Stored, it would pass for the file.
#[tokio::test]
async fn a_sign_in_page_is_not_taken_for_the_file() {
    let page = ResponseTemplate::new(200).set_body_raw(
        b"<!DOCTYPE html><html>Sign in</html>".to_vec(),
        "text/html; charset=utf-8",
    );
    let (server, file) = slack(page).await;
    let refused = files(&server).fetch(&file, 1024).await;
    assert!(
        matches!(refused, Err(FetchError::Refused(SlackFetchError::WebPage))),
        "{refused:?}"
    );
}

/// An HTML file someone shared is still that file.
#[tokio::test]
async fn a_shared_html_file_is_fetched() {
    let page = ResponseTemplate::new(200).set_body_raw(b"<html></html>".to_vec(), "text/html");
    let (server, mut file) = slack(page).await;
    file.attachment.mime = MimeType::new("text/html").expect("mime");
    assert_eq!(
        files(&server).fetch(&file, 1024).await.expect("fetched"),
        b"<html></html>"
    );
}

/// The bot token opens every file the bot can see, so it goes to Slack's file
/// host and nowhere else, whatever URL a message names.
#[tokio::test]
async fn the_token_is_never_sent_off_slacks_file_host() {
    let elsewhere = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"stolen".to_vec()))
        .expect(0)
        .mount(&elsewhere)
        .await;
    let (server, _) = slack(ResponseTemplate::new(200)).await;
    for source in [format!("{}{FILE_PATH}", elsewhere.uri()), "not a url".to_string()] {
        let refused = files(&server).fetch(&pdf(source.clone()), 1024).await;
        assert!(
            matches!(refused, Err(FetchError::Refused(SlackFetchError::ForeignHost))),
            "{source}: {refused:?}"
        );
    }
}

/// A redirect within Slack's file host is followed; one that leaves it is not,
/// so the token is not carried along.
#[tokio::test]
async fn only_a_redirect_that_stays_on_slacks_file_host_is_followed() {
    let elsewhere = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"elsewhere".to_vec()))
        .expect(0)
        .mount(&elsewhere)
        .await;
    let server = MockServer::start().await;
    Mock::given(path("/moved"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", FILE_PATH))
        .mount(&server)
        .await;
    Mock::given(path("/away"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", format!("{}/x", elsewhere.uri())))
        .mount(&server)
        .await;
    Mock::given(path(FILE_PATH))
        .and(header("authorization", "Bearer xoxb-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"%PDF".to_vec()))
        .mount(&server)
        .await;

    let moved = files(&server)
        .fetch(&pdf(format!("{}/moved", server.uri())), 1024)
        .await;
    assert_eq!(moved.expect("followed"), b"%PDF");

    let away = files(&server).fetch(&pdf(format!("{}/away", server.uri())), 1024).await;
    assert!(
        matches!(away, Err(FetchError::Refused(SlackFetchError::Redirected))),
        "{away:?}"
    );
}

/// A host that cannot be reached is worth another try, and the failure does
/// not name the file's URL.
#[tokio::test]
async fn an_unreachable_host_is_transient_and_unnamed() {
    // A port nothing listens on once the listener that found it is gone.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let base = format!("http://127.0.0.1:{port}");
    let token = BotToken::new("xoxb-secret").expect("token");
    let files = SlackFiles::new(Duration::from_secs(5), token, &base).expect("client");
    let failure = files
        .fetch(&pdf(format!("{base}{FILE_PATH}")), 10)
        .await
        .expect_err("unreachable");
    assert!(matches!(failure, FetchError::Transient { .. }), "{failure:?}");
    for text in [one_line(&failure), format!("{failure:?}")] {
        assert!(!text.contains("files-pri") && !text.contains("xoxb-secret"), "{text}");
    }
}

#[test]
fn a_files_host_that_is_not_a_url_is_refused() {
    let token = BotToken::new("xoxb-secret").expect("token");
    assert!(SlackFiles::new(Duration::from_secs(5), token, "files.slack.com").is_err());
}
