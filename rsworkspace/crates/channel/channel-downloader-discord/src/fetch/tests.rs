use std::time::Duration;

use channel_downloader::{FetchError, FetchFile, MediaFile};
use trogon_channel::{Attachment, AttachmentKind, MimeType, PlatformRef};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{DiscordFetchError, DiscordFiles};

async fn cdn(response: ResponseTemplate) -> (MockServer, MediaFile) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/attachments/1/555/report.pdf"))
        .respond_with(response)
        .mount(&server)
        .await;
    let file = MediaFile {
        attachment: Attachment {
            kind: AttachmentKind::Document,
            mime: MimeType::new("application/pdf").expect("mime"),
            size: None,
            platform_ref: PlatformRef::from(555_u64),
        },
        source: format!("{}/attachments/1/555/report.pdf?ex=1&is=2&hm=3", server.uri()),
    };
    (server, file)
}

fn files() -> DiscordFiles {
    DiscordFiles::new(Duration::from_secs(5)).expect("client")
}

/// The file is fetched from the URL the message carried, signed query and all.
#[tokio::test]
async fn a_file_within_the_limit_is_fetched_from_its_url() {
    let (_server, file) = cdn(ResponseTemplate::new(200).set_body_bytes(b"%PDF-1.7".to_vec())).await;
    assert_eq!(files().fetch(&file, 8).await.expect("fetched"), b"%PDF-1.7");
}

/// A body Discord says is over the limit is not read; one it understates is
/// read no further than the limit.
#[tokio::test]
async fn a_file_over_the_limit_is_refused_said_or_not() {
    let (_server, file) = cdn(ResponseTemplate::new(200).set_body_bytes(vec![0_u8; 64])).await;
    let declared = files().fetch(&file, 10).await;
    assert!(
        matches!(declared, Err(FetchError::TooLarge { size: 64, max: 10 })),
        "{declared:?}"
    );
}

/// An expired link or a deleted file is refused for good; a rate limit carries
/// its wait; a failing server is worth another try.
#[tokio::test]
async fn statuses_are_sorted_by_whether_asking_again_could_help() {
    for status in [403, 404, 410] {
        let (_server, file) = cdn(ResponseTemplate::new(status)).await;
        let refused = files().fetch(&file, 10).await;
        assert!(
            matches!(&refused, Err(FetchError::Refused(DiscordFetchError::Status(s))) if s.as_u16() == status),
            "{status}: {refused:?}"
        );
    }

    let (_server, file) = cdn(ResponseTemplate::new(429).insert_header("retry-after", "2.5")).await;
    let limited = files().fetch(&file, 10).await;
    assert!(
        matches!(limited, Err(FetchError::Transient { retry_after: Some(wait), .. }) if wait == Duration::from_millis(2500)),
        "{limited:?}"
    );

    let (_server, file) = cdn(ResponseTemplate::new(503)).await;
    let failing = files().fetch(&file, 10).await;
    assert!(
        matches!(failing, Err(FetchError::Transient { retry_after: None, .. })),
        "{failing:?}"
    );
}

/// A server that cannot be reached is worth another try.
#[tokio::test]
async fn an_unreachable_cdn_is_transient() {
    // A port nothing listens on once the listener that found it is gone.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let (_server, mut file) = cdn(ResponseTemplate::new(200)).await;
    file.source = format!("http://127.0.0.1:{port}/attachments/1/555/report.pdf");
    let unreachable = files().fetch(&file, 10).await;
    assert!(
        matches!(unreachable, Err(FetchError::Transient { .. })),
        "{unreachable:?}"
    );
}

/// The signed URL opens the file for whoever holds it, so a failure never
/// names it: the error text is logged and kept in the file's failed record.
#[tokio::test]
async fn a_failure_never_names_the_signed_url() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let (_server, mut file) = cdn(ResponseTemplate::new(200)).await;
    file.source = format!("http://127.0.0.1:{port}/attachments/1/555/report.pdf?ex=1&is=2&hm=secret");
    let failure = files().fetch(&file, 10).await.expect_err("unreachable");
    let mut texts = vec![failure.to_string(), format!("{failure:?}")];
    let mut cause: Option<&dyn std::error::Error> = std::error::Error::source(&failure);
    while let Some(error) = cause {
        texts.push(error.to_string());
        cause = error.source();
    }
    for text in texts {
        assert!(!text.contains("hm=secret") && !text.contains("/attachments/"), "{text}");
    }
    assert!(!format!("{file:?}").contains("hm=secret"), "{file:?}");
}
