use super::{TelegramFetchError, TelegramFiles, bot};
use crate::constants::BOT_API_MAX_BYTES;
use channel_downloader::MediaFile;
use channel_downloader::{FetchError, FetchFile};
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::time::Duration;
use teloxide::{ApiError, Bot, DownloadError, RequestError};
use trogon_channel::{Attachment, AttachmentKind, MimeType, PlatformRef};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// By default the downloader fetches what the public Bot API serves a bot.
#[test]
fn the_default_limit_is_the_bot_apis() {
    assert_eq!(BOT_API_MAX_BYTES.get(), 20 * 1024 * 1024);
}

async fn bot_api(status: u16, answer: &str) -> (MockServer, TelegramFiles) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/bottoken/GetFile"))
        .respond_with(ResponseTemplate::new(status).set_body_raw(answer, "application/json"))
        .mount(&server)
        .await;
    let files = TelegramFiles::new(Bot::new("token").set_api_url(server.uri().parse().expect("url")));
    (server, files)
}

fn doc() -> MediaFile {
    MediaFile {
        attachment: Attachment {
            kind: AttachmentKind::Document,
            mime: MimeType::new("application/pdf").expect("mime"),
            size: None,
            platform_ref: PlatformRef::new("doc").expect("handle"),
        },
        source: "doc".to_owned(),
    }
}

/// The Bot API may leave `file_size` out; the download is bounded all the same.
#[tokio::test]
async fn a_file_telegram_gives_no_size_for_is_still_held_to_the_limit() {
    let (server, files) = bot_api(
        200,
        r#"{"ok":true,"result":{"file_id":"doc","file_unique_id":"u-doc","file_path":"doc"}}"#,
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/file/bottoken/doc"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0; 11]))
        .mount(&server)
        .await;

    let over = files.fetch(&doc(), 10).await;
    assert!(matches!(over, Err(FetchError::RanPastLimit { max: 10 })), "{over:?}");
    let within = files.fetch(&doc(), 11).await.expect("within the limit");
    assert_eq!(within, [0; 11]);
}

/// A handle Telegram says is not one never becomes one; an answer teloxide has
/// no name for may be a server having a bad minute.
#[tokio::test]
async fn only_a_refusal_teloxide_knows_is_permanent() {
    let (_server, files) = bot_api(
        400,
        r#"{"ok":false,"error_code":400,"description":"Bad Request: invalid file id"}"#,
    )
    .await;
    let known = files.fetch(&doc(), 10).await;
    assert!(
        matches!(
            known,
            Err(FetchError::Refused(TelegramFetchError::Request(RequestError::Api(
                ApiError::FileIdInvalid
            ))))
        ),
        "{known:?}"
    );

    let (_server, files) = bot_api(
        400,
        r#"{"ok":false,"error_code":400,"description":"Internal Server Error"}"#,
    )
    .await;
    let unknown = files.fetch(&doc(), 10).await;
    assert!(
        matches!(
            unknown,
            Err(FetchError::Transient {
                source: TelegramFetchError::Request(RequestError::Api(ApiError::Unknown(_))),
                retry_after: None
            })
        ),
        "{unknown:?}"
    );
}

/// A rate limit says how long to wait, and the retry is told.
#[tokio::test]
async fn a_rate_limit_carries_its_wait() {
    let (_server, files) = bot_api(
        429,
        r#"{"ok":false,"error_code":429,"description":"Too Many Requests: retry after 60","parameters":{"retry_after":60}}"#,
    )
    .await;
    let limited = files.fetch(&doc(), 10).await;
    assert!(
        matches!(limited, Err(FetchError::Transient { retry_after: Some(wait), .. }) if wait == Duration::from_secs(60)),
        "{limited:?}"
    );
}

/// A Bot API that answers `getFile` unless it is to stall there, and otherwise
/// stalls part way through the file. Nothing it accepts is ever closed.
fn stalling_bot_api(stalls_at_get_file: bool) -> TelegramFiles {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for connection in listener.incoming() {
            let mut connection = connection.expect("accepted");
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") && connection.read(&mut byte).expect("read") == 1 {
                request.push(byte[0]);
            }
            if !request.starts_with(b"POST") {
                let part = "HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nabcd";
                connection.write_all(part.as_bytes()).expect("write");
            } else if !stalls_at_get_file {
                while byte != *b"}" && connection.read(&mut byte).expect("read") == 1 {}
                let answer = r#"{"ok":true,"result":{"file_id":"doc","file_unique_id":"u-doc","file_path":"doc","file_size":8}}"#;
                let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n";
                write!(connection, "{head}Content-Length: {}\r\n\r\n{answer}", answer.len()).expect("write");
            }
            held.push(connection);
        }
    });
    let bot = bot("token", Duration::from_millis(300)).expect("bot");
    TelegramFiles::new(bot.set_api_url(url.parse().expect("url")))
}

/// A Telegram that stops answering ends as a try to repeat rather than holding
/// the fetch, whether it stalls before naming the file or while sending it.
#[tokio::test]
async fn a_stalled_request_is_given_up_on_and_transient() {
    let get_file = tokio::time::timeout(Duration::from_secs(5), stalling_bot_api(true).fetch(&doc(), 10))
        .await
        .expect("given up on");
    assert!(
        matches!(&get_file, Err(FetchError::Transient { source: TelegramFetchError::Request(RequestError::Network(e)), .. }) if e.is_timeout()),
        "{get_file:?}"
    );

    let body = tokio::time::timeout(Duration::from_secs(5), stalling_bot_api(false).fetch(&doc(), 10))
        .await
        .expect("given up on");
    assert!(
        matches!(&body, Err(FetchError::Transient { source: TelegramFetchError::Download(DownloadError::Network(e)), .. }) if e.is_timeout()),
        "{body:?}"
    );
}
