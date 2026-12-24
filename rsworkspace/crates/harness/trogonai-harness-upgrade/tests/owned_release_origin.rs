//! Release requests cannot cross the product ownership boundary.

#![allow(clippy::unwrap_used)]

use futures_executor::block_on;
use futures_util::FutureExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::memory::{
    FixedEntropy, FixedExecutable, FixedTimer, MemoryFileSystem, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_types::Channel;
use trogonai_harness_upgrade::{CdnBase, UpgradeError, fetch_target};

const REPO: &str = "https://github.com/TrogonStack/trogonai";
const API: &str = "https://api.github.com/repos/TrogonStack/trogonai";
const RELEASE_TAGS: &str = "https://api.github.com/repos/TrogonStack/trogonai/git/matching-refs/tags/trogonai-agent@v";

fn agent_tag(version: &str) -> String {
    format!("trogonai-agent@v{version}")
}

/// Where GitHub says a release asset lives, which percent-encodes the `@` of a component tag.
fn download_url(tag: &str, name: &str) -> String {
    format!("{REPO}/releases/download/{}/{name}", tag.replace('@', "%40"))
}

fn tag_refs(tags: &[&str]) -> String {
    let refs: Vec<_> = tags
        .iter()
        .map(|tag| {
            json!({
                "ref": format!("refs/tags/{tag}"),
                "node_id": "REF_kwDO",
                "url": format!("{API}/git/refs/tags/{tag}"),
                "object": {"sha": "0123456789abcdef0123456789abcdef01234567", "type": "commit"}
            })
        })
        .collect();
    Value::Array(refs).to_string()
}

#[test]
fn release_notices_link_only_to_the_owned_product() {
    for (channel, previous, revision, expected) in [
        (Channel::Stable, "", "", format!("{REPO}/releases")),
        (
            Channel::Dev,
            "1111111",
            "2222222",
            format!("{REPO}/compare/1111111...2222222"),
        ),
    ] {
        let destination = trogonai_harness_upgrade::destination(channel, "v1.2.3", previous, revision).unwrap();
        let mut url = String::new();
        destination.write_url(&mut url).unwrap();
        assert_eq!(url, expected);
    }
}

fn release(tag: &str, prerelease: bool) -> Value {
    let platform = trogonai_harness_upgrade::PLATFORM.unwrap();
    let assets: Vec<_> = [
        format!("trogonai-{platform}.tar.gz"),
        format!("trogonai-{platform}.tar.gz.sha256"),
        "dev.json".to_owned(),
    ]
    .into_iter()
    .map(|name| {
        json!({
            "browser_download_url": download_url(tag, &name),
            "name": name, "state": "uploaded"
        })
    })
    .collect();
    json!({"tag_name": tag, "draft": false, "prerelease": prerelease, "assets": assets})
}

fn assert_owned_api_request(request: &trogonai_harness_host::HttpRequest) {
    assert_eq!(request.redirects, trogonai_harness_host::Redirects::Returned);
    assert_eq!(
        request.headers.get("accept").map(String::as_str),
        Some("application/vnd.github+json")
    );
    assert_eq!(
        request.headers.get("x-github-api-version").map(String::as_str),
        Some("2026-03-10")
    );
    assert!(!request.headers.contains_key("authorization"));
}

#[test]
fn stable_discovery_finds_the_highest_component_tagged_agent_release() {
    let latest = agent_tag("1.10.0");
    let http = ScriptedTransport::new()
        .answering(ScriptedReply::json(&tag_refs(&[
            &agent_tag("1.2.3"),
            &latest,
            &agent_tag("1.9.9"),
        ])))
        .answering(ScriptedReply::json(&release(&latest, false).to_string()));
    let target = block_on(fetch_target(&http, Channel::Stable, &CdnBase::published(), None)).unwrap();
    assert_eq!(target.version().as_str(), "1.10.0");
    assert_eq!(target.artifact_ref(), latest);
    let sent = http.sent();
    assert_eq!(
        sent.iter().map(|request| request.url.clone()).collect::<Vec<_>>(),
        [RELEASE_TAGS.to_owned(), format!("{API}/releases/tags/{latest}")]
    );
    for request in &sent {
        assert_owned_api_request(request);
    }
    http.assert_consumed();
}

#[test]
fn stable_discovery_ignores_every_tag_that_is_not_an_agent_release() {
    let http = ScriptedTransport::new()
        .answering(ScriptedReply::json(&tag_refs(&[
            "v9.9.9",
            "9.9.9",
            "acp-nats-stdio@v9.9.9",
            "trogonai-agent@9.9.9",
            "trogonai-agent@vv9.9.9",
            "trogonai-agent@v9.9",
            "trogonai-agent@v9.9.9-rc.1",
            "trogonai-agent@v9.9.9/elsewhere",
            "dev",
            "dev-0123456789abcdef",
            &agent_tag("1.2.3"),
        ])))
        .answering(ScriptedReply::json(&release(&agent_tag("1.2.3"), false).to_string()));
    let target = block_on(fetch_target(&http, Channel::Stable, &CdnBase::published(), None)).unwrap();
    assert_eq!(target.version().as_str(), "1.2.3");
    assert_eq!(target.artifact_ref(), agent_tag("1.2.3"));
    http.assert_consumed();
}

#[test]
fn stable_discovery_refuses_a_repository_with_no_agent_release_tag() {
    let mut listings = vec![
        "[]".to_owned(),
        "{}".to_owned(),
        "not json".to_owned(),
        r#"[{"ref":1}]"#.to_owned(),
        tag_refs(&["v1.2.3", "1.2.3", "acp-nats-stdio@v1.2.3"]),
    ];
    let mut branch: Value = serde_json::from_str(&tag_refs(&[&agent_tag("1.2.3")])).unwrap();
    branch[0]["ref"] = json!(format!("refs/heads/{}", agent_tag("1.2.3")));
    listings.push(branch.to_string());
    for listing in listings {
        let http = ScriptedTransport::new().answering(ScriptedReply::json(&listing));
        assert_eq!(
            block_on(fetch_target(&http, Channel::Stable, &CdnBase::published(), None)),
            Err(UpgradeError::FetchFailed),
            "accepted {listing}"
        );
        assert_eq!(http.sent().len(), 1);
        http.assert_consumed();
    }
}

#[test]
fn stable_discovery_refuses_a_tag_listing_larger_than_it_reads() {
    let http = ScriptedTransport::new().answering(
        ScriptedReply::new(200)
            .header("content-length", "1073741824")
            .body(tag_refs(&[&agent_tag("1.2.3")]).as_bytes()),
    );
    assert_eq!(
        block_on(fetch_target(&http, Channel::Stable, &CdnBase::published(), None)),
        Err(UpgradeError::FetchFailed)
    );
    assert_eq!(http.sent().len(), 1);
    http.assert_consumed();
}

#[test]
fn stable_discovery_refuses_draft_prerelease_or_mismatched_releases() {
    let tag = agent_tag("1.2.3");
    let mut malformed = vec![json!({}), json!([]), json!({"tag_name": tag})];
    for other in [
        "v1.2.3",
        "1.2.3",
        "trogonai-agent@v1.2.4",
        "acp-nats-stdio@v1.2.3",
        "../1.2.3",
        "%2e%2e",
        " trogonai-agent@v1.2.3 ",
        "trogonai-agent@v1.2.3?x=1",
        "trogonai-agent@v1.2.3#fragment",
    ] {
        malformed.push(release(other, false));
    }
    let mut draft = release(&tag, false);
    draft["draft"] = json!(true);
    malformed.push(draft);
    malformed.push(release(&tag, true));
    for document in malformed {
        let http = ScriptedTransport::new()
            .answering(ScriptedReply::json(&tag_refs(&[&tag])))
            .answering(ScriptedReply::json(&document.to_string()));
        assert_eq!(
            block_on(fetch_target(&http, Channel::Stable, &CdnBase::published(), None)),
            Err(UpgradeError::FetchFailed),
            "accepted {document}"
        );
        assert_eq!(http.sent().len(), 2);
        http.assert_consumed();
    }
}

#[test]
fn published_dev_discovery_never_requests_a_bare_tag() {
    let http = ScriptedTransport::new().answering(ScriptedReply::new(404));
    let result = block_on(fetch_target(&http, Channel::Dev, &CdnBase::published(), None));
    assert!(http.sent().is_empty());
    assert_eq!(result, Err(UpgradeError::FetchFailed));
}

struct ExtractedRelease {
    files: trogonai_harness_host::memory::MemoryFileSystem,
    version: String,
}

#[async_trait::async_trait]
impl trogonai_harness_host::ProcessSpawn for ExtractedRelease {
    async fn run(
        &self,
        command: trogonai_harness_host::Command,
    ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        if command.program == "tar" {
            self.files
                .write(
                    &std::path::Path::new(&command.args[3]).join("trogonai"),
                    b"checked Rust executable",
                )
                .await
                .unwrap();
        } else {
            assert_eq!(command.args, ["--version"]);
            assert_eq!(
                self.files.snapshot(&command.program).as_deref(),
                Some("checked Rust executable")
            );
        }
        Ok(trogonai_harness_host::ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: trogonai_harness_host::ExitStatus::Code(0),
            stdout: format!("{}\n", self.version).into_bytes(),
            stderr: Vec::new(),
        })
    }
}

fn install_with(
    http: &ScriptedTransport,
    target: &trogonai_harness_upgrade::Target,
) -> (
    Result<(), UpgradeError>,
    trogonai_harness_host::memory::MemoryFileSystem,
) {
    let files = MemoryFileSystem::new()
        .with_file("/install/trogonai", "previous executable")
        .with_file("/profile/.trogonai-agent/settings.json", "retained settings")
        .with_file("/profile/.trogonai-agent/sessions/retained.jsonl", "retained session");
    let process = ExtractedRelease {
        files: files.clone(),
        version: target.version().as_str().to_owned(),
    };
    let environment = trogonai_harness_host::MapEnvironment::new().with("TMPDIR", "/scratch");
    let host = trogonai_harness_upgrade::UpgradeHost {
        http,
        files: &files,
        processes: &process,
        entropy: &FixedEntropy::zeroed(),
        environment: &environment,
        executable: &FixedExecutable::at("/install/trogonai"),
        timer: &FixedTimer::default(),
    };
    let outcome = block_on(trogonai_harness_upgrade::install(
        &host,
        &trogonai_harness_upgrade::InstallRequest {
            target,
            cdn: &CdnBase::published(),
            temp_prefix: "release",
            progress: None,
            cancel: None,
            installation: trogonai_harness_upgrade::Installation::Atomic,
        },
    ));
    assert_eq!(
        files.snapshot("/profile/.trogonai-agent/settings.json").as_deref(),
        Some("retained settings")
    );
    assert_eq!(
        files
            .snapshot("/profile/.trogonai-agent/sessions/retained.jsonl")
            .as_deref(),
        Some("retained session")
    );
    assert!(!files.paths().iter().any(|path| path.starts_with("/scratch")));
    (outcome, files)
}

fn archive_replies(http: ScriptedTransport) -> ScriptedTransport {
    let archive = b"owned Rust release archive";
    let checksum = Sha256::digest(archive)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    http.answering(ScriptedReply::new(200).body(archive))
        .answering(ScriptedReply::new(200).body(checksum.as_bytes()))
}

#[test]
fn published_install_and_rollback_resolve_owned_tagged_assets_before_replacement() {
    for version in ["1.2.3", "1.2.2"] {
        let tag = agent_tag(version);
        let http =
            archive_replies(ScriptedTransport::new().answering(ScriptedReply::json(&release(&tag, false).to_string())));
        let target = trogonai_harness_upgrade::Target::stable(version).unwrap();
        let (outcome, files) = install_with(&http, &target);
        assert_eq!(outcome, Ok(()));
        assert_eq!(
            files.snapshot("/install/trogonai").as_deref(),
            Some("checked Rust executable")
        );
        let platform = trogonai_harness_upgrade::PLATFORM.unwrap();
        assert_eq!(
            http.sent()
                .iter()
                .map(|request| request.url.clone())
                .collect::<Vec<_>>(),
            [
                format!("{API}/releases/tags/trogonai-agent@v{version}"),
                format!("{REPO}/releases/download/trogonai-agent%40v{version}/trogonai-{platform}.tar.gz"),
                format!("{REPO}/releases/download/trogonai-agent%40v{version}/trogonai-{platform}.tar.gz.sha256"),
            ]
        );
        http.assert_consumed();
    }
}

#[test]
fn published_dev_install_never_requests_a_bare_tag() {
    let target =
        trogonai_harness_upgrade::Target::from_dev_manifest(br#"{"version":"1.2.3","commit":"0123456789abcdef"}"#)
            .unwrap();
    let http = ScriptedTransport::new().answering(ScriptedReply::new(404));
    let (result, files) = install_with(&http, &target);
    assert!(http.sent().is_empty());
    assert_eq!(result, Err(UpgradeError::FetchFailed));
    assert_eq!(
        files.snapshot("/install/trogonai").as_deref(),
        Some("previous executable")
    );
}

#[test]
fn inaccessible_private_or_missing_releases_do_not_fetch_or_replace_any_binary() {
    for status in [301, 302, 401, 403, 404, 429, 500] {
        let http = ScriptedTransport::new().answering(ScriptedReply::new(status));
        let (outcome, files) = install_with(&http, &trogonai_harness_upgrade::Target::stable("1.2.3").unwrap());
        assert_eq!(outcome, Err(UpgradeError::FetchFailed));
        assert_eq!(
            files.snapshot("/install/trogonai").as_deref(),
            Some("previous executable")
        );
        assert_eq!(http.sent().len(), 1);
        http.assert_consumed();
    }
}

#[test]
fn untrusted_release_assets_are_refused_before_any_archive_download() {
    let tag = agent_tag("1.2.3");
    let platform = trogonai_harness_upgrade::PLATFORM.unwrap();
    let mut documents = Vec::new();
    for url in [
        "https://unrelated.example/binary.tar.gz".to_owned(),
        "https://github.com/other/project/releases/download/trogonai-agent%40v1.2.3/trogonai.tar.gz".to_owned(),
        "https://github.com/TrogonStack/trogonai/releases/download/trogonai-agent%40v1.2.3/../binary.tar.gz".to_owned(),
        download_url("v1.2.3", &format!("trogonai-{platform}.tar.gz")),
        download_url("1.2.3", &format!("trogonai-{platform}.tar.gz")),
    ] {
        let mut document = release(&tag, false);
        document["assets"][0]["browser_download_url"] = json!(url);
        documents.push(document);
    }
    let mut duplicate = release(&tag, false);
    let asset = duplicate["assets"][0].clone();
    duplicate["assets"].as_array_mut().unwrap().push(asset);
    documents.push(duplicate);
    let mut pending = release(&tag, false);
    pending["assets"][0]["state"] = json!("new");
    documents.push(pending);
    let mut missing = release(&tag, false);
    missing["assets"] = json!([]);
    documents.push(missing);
    documents.push(release(&agent_tag("1.2.4"), false));
    documents.push(release("v1.2.3", false));
    documents.push(release("1.2.3", false));
    documents.push(release(&tag, true));
    for document in documents {
        let http = ScriptedTransport::new().answering(ScriptedReply::json(&document.to_string()));
        let (outcome, files) = install_with(&http, &trogonai_harness_upgrade::Target::stable("1.2.3").unwrap());
        assert_eq!(outcome, Err(UpgradeError::FetchFailed), "accepted {document}");
        assert_eq!(
            files.snapshot("/install/trogonai").as_deref(),
            Some("previous executable")
        );
        assert_eq!(http.sent().len(), 1);
        http.assert_consumed();
    }
}

#[test]
fn a_forged_target_cannot_turn_a_release_tag_into_a_path() {
    for artifact_ref in [
        "../trogonai-agent@v1.2.3",
        "trogonai-agent@v1.2.3/elsewhere",
        "trogonai-agent@v1.2.4",
        " trogonai-agent@v1.2.3 ",
        "trogonai-agent@1.2.3",
        "acp-nats-stdio@v1.2.3",
        "v1.2.3",
        "1.2.3",
    ] {
        let target = trogonai_harness_upgrade::Target::Stable {
            version: trogonai_harness_upgrade::Version::parse("1.2.3").unwrap(),
            artifact_ref: artifact_ref.to_owned(),
        };
        let http = ScriptedTransport::new();
        assert_eq!(install_with(&http, &target).0, Err(UpgradeError::FetchFailed));
        assert!(http.sent().is_empty());
        http.assert_consumed();
    }
}

#[test]
fn cancelling_a_silent_release_body_finishes_without_another_chunk() {
    let http = ScriptedTransport::new().answering(ScriptedReply::new(200).pending_body());
    let cancel = trogonai_harness_host::CancelToken::new();
    let base = CdnBase::published();
    let mut operation = Box::pin(fetch_target(&http, Channel::Stable, &base, Some(&cancel)));
    assert!(operation.as_mut().now_or_never().is_none());
    cancel.cancel();
    assert_eq!(operation.as_mut().now_or_never(), Some(Err(UpgradeError::Cancelled)));
    http.assert_consumed();
}

#[test]
fn cancelling_a_silent_archive_body_does_not_write_a_partial_download() {
    let http = ScriptedTransport::new().answering(ScriptedReply::new(200).pending_body());
    let files = trogonai_harness_host::memory::MemoryFileSystem::new();
    let cancel = trogonai_harness_host::CancelToken::new();
    let dest = std::path::Path::new("/archive.tar.gz");
    let url = download_url(&agent_tag("1.2.3"), "trogonai-test.tar.gz");
    let mut operation = Box::pin(trogonai_harness_upgrade::download_file(
        &http,
        &files,
        &url,
        dest,
        None,
        Some(&cancel),
    ));
    assert!(operation.as_mut().now_or_never().is_none());
    cancel.cancel();
    assert_eq!(operation.as_mut().now_or_never(), Some(Err(UpgradeError::Cancelled)));
    assert!(files.paths().is_empty());
    http.assert_consumed();
}

struct SilentHttp;

struct SilentExtraction(std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl trogonai_harness_host::ProcessSpawn for SilentExtraction {
    async fn run(
        &self,
        command: trogonai_harness_host::Command,
    ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        assert_eq!(command.program, "tar");
        self.0.store(true, std::sync::atomic::Ordering::Release);
        std::future::pending().await
    }
}

#[test]
fn cancellation_interrupts_archive_extraction_before_binary_replacement() {
    let http = archive_replies(
        ScriptedTransport::new().answering(ScriptedReply::json(&release(&agent_tag("1.2.3"), false).to_string())),
    );
    let files = MemoryFileSystem::new().with_file("/install/trogonai", "previous executable");
    let processes = SilentExtraction(std::sync::atomic::AtomicBool::new(false));
    let environment = trogonai_harness_host::MapEnvironment::new().with("TMPDIR", "/scratch");
    let cancel = trogonai_harness_host::CancelToken::new();
    let target = trogonai_harness_upgrade::Target::stable("1.2.3").unwrap();
    let source = CdnBase::published();
    let host = trogonai_harness_upgrade::UpgradeHost {
        http: &http,
        files: &files,
        processes: &processes,
        entropy: &FixedEntropy::zeroed(),
        environment: &environment,
        executable: &FixedExecutable::at("/install/trogonai"),
        timer: &FixedTimer::default(),
    };
    let request = trogonai_harness_upgrade::InstallRequest {
        target: &target,
        cdn: &source,
        temp_prefix: "release",
        progress: None,
        cancel: Some(&cancel),
        installation: trogonai_harness_upgrade::Installation::Atomic,
    };
    let mut operation = Box::pin(trogonai_harness_upgrade::install(&host, &request));
    assert!(operation.as_mut().now_or_never().is_none());
    assert!(processes.0.load(std::sync::atomic::Ordering::Acquire));
    cancel.cancel();
    assert_eq!(operation.as_mut().now_or_never(), Some(Err(UpgradeError::Cancelled)));
    assert_eq!(
        files.snapshot("/install/trogonai").as_deref(),
        Some("previous executable")
    );
    assert!(!files.paths().iter().any(|path| path.starts_with("/scratch")));
    http.assert_consumed();
}

#[async_trait::async_trait]
impl trogonai_harness_host::HttpTransport for SilentHttp {
    async fn send(
        &self,
        request: trogonai_harness_host::HttpRequest,
    ) -> Result<trogonai_harness_host::HttpResponse, trogonai_harness_host::HttpError> {
        assert_eq!(request.url, RELEASE_TAGS);
        std::future::pending().await
    }
}

#[test]
fn cancellation_interrupts_a_release_request_before_response_headers_arrive() {
    let cancel = trogonai_harness_host::CancelToken::new();
    let base = CdnBase::published();
    let mut operation = Box::pin(fetch_target(&SilentHttp, Channel::Stable, &base, Some(&cancel)));
    assert!(operation.as_mut().now_or_never().is_none());
    cancel.cancel();
    assert_eq!(operation.as_mut().now_or_never(), Some(Err(UpgradeError::Cancelled)));
}

#[test]
fn stable_discovery_requests_only_the_owned_github_repository() {
    let http = ScriptedTransport::new().answering(ScriptedReply::new(404));
    let outcome = block_on(fetch_target(&http, Channel::Stable, &CdnBase::published(), None));
    assert_eq!(outcome, Err(UpgradeError::FetchFailed));
    assert_eq!(http.sent().len(), 1);
    assert_eq!(http.sent()[0].url, RELEASE_TAGS);
    http.assert_consumed();
}
