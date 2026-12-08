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
            "browser_download_url": format!("{REPO}/releases/download/{tag}/{name}"),
            "name": name, "state": "uploaded"
        })
    })
    .collect();
    json!({"tag_name": tag, "draft": false, "prerelease": prerelease, "assets": assets})
}

#[test]
fn stable_github_metadata_preserves_the_validated_release_tag() {
    let http = ScriptedTransport::new().answering(ScriptedReply::json(&release("v1.2.3", false).to_string()));
    let target = block_on(fetch_target(&http, Channel::Stable, &CdnBase::published(), None)).unwrap();
    assert_eq!(target.version().as_str(), "1.2.3");
    assert_eq!(target.artifact_ref(), "v1.2.3");
    let request = &http.sent()[0];
    assert_eq!(request.url, format!("{API}/releases/latest"));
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
    http.assert_consumed();
}

#[test]
fn stable_discovery_refuses_draft_prerelease_or_unsafe_tags() {
    let mut malformed = vec![json!({}), json!([]), json!({"tag_name":"v1.2.3"})];
    for tag in [
        "../1.2.3",
        "v1.2.3/elsewhere",
        "%2e%2e",
        " v1.2.3 ",
        "v1.2.3?x=1",
        "v1.2.3#fragment",
    ] {
        malformed.push(release(tag, false));
    }
    let mut draft = release("v1.2.3", false);
    draft["draft"] = json!(true);
    malformed.push(draft);
    malformed.push(release("v1.2.3", true));
    for document in malformed {
        let http = ScriptedTransport::new().answering(ScriptedReply::json(&document.to_string()));
        assert_eq!(
            block_on(fetch_target(&http, Channel::Stable, &CdnBase::published(), None)),
            Err(UpgradeError::FetchFailed),
            "accepted {document}"
        );
        assert_eq!(http.sent().len(), 1);
        http.assert_consumed();
    }
}

#[test]
fn dev_discovery_downloads_only_the_owned_prerelease_manifest() {
    let http = ScriptedTransport::new()
        .answering(ScriptedReply::json(&release("dev", true).to_string()))
        .answering(ScriptedReply::json(
            r#"{"version":"1.2.3","commit":"0123456789abcdef"}"#,
        ));
    let target = block_on(fetch_target(&http, Channel::Dev, &CdnBase::published(), None)).unwrap();
    assert_eq!(target.revision().unwrap().as_str(), "0123456789abcdef");
    assert_eq!(http.sent()[0].url, format!("{API}/releases/tags/dev"));
    assert_eq!(http.sent()[1].url, format!("{REPO}/releases/download/dev/dev.json"));
    http.assert_consumed();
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
    for tag in ["v1.2.3", "v1.2.2"] {
        let http =
            archive_replies(ScriptedTransport::new().answering(ScriptedReply::json(&release(tag, false).to_string())));
        let target = trogonai_harness_upgrade::Target::stable(tag).unwrap();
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
                format!("{API}/releases/tags/{tag}"),
                format!("{REPO}/releases/download/{tag}/trogonai-{platform}.tar.gz"),
                format!("{REPO}/releases/download/{tag}/trogonai-{platform}.tar.gz.sha256"),
            ]
        );
        http.assert_consumed();
    }
}

#[test]
fn a_dev_install_resolves_immutable_revision_tagged_assets() {
    let target =
        trogonai_harness_upgrade::Target::from_dev_manifest(br#"{"version":"1.2.3","commit":"0123456789abcdef"}"#)
            .unwrap();
    let tag = "dev-0123456789abcdef";
    let http =
        archive_replies(ScriptedTransport::new().answering(ScriptedReply::json(&release(tag, true).to_string())));
    assert_eq!(install_with(&http, &target).0, Ok(()));
    assert_eq!(http.sent()[0].url, format!("{API}/releases/tags/{tag}"));
    assert!(
        http.sent()[1]
            .url
            .starts_with(&format!("{REPO}/releases/download/{tag}/"))
    );
    http.assert_consumed();
}

#[test]
fn inaccessible_private_or_missing_releases_do_not_fetch_or_replace_any_binary() {
    for status in [301, 302, 401, 403, 404, 429, 500] {
        let http = ScriptedTransport::new().answering(ScriptedReply::new(status));
        let (outcome, files) = install_with(&http, &trogonai_harness_upgrade::Target::stable("v1.2.3").unwrap());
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
    let mut documents = Vec::new();
    for url in [
        "https://unrelated.example/binary.tar.gz",
        "https://github.com/other/project/releases/download/v1.2.3/trogonai.tar.gz",
        "https://github.com/TrogonStack/trogonai/releases/download/v1.2.3/../binary.tar.gz",
    ] {
        let mut document = release("v1.2.3", false);
        document["assets"][0]["browser_download_url"] = json!(url);
        documents.push(document);
    }
    let mut duplicate = release("v1.2.3", false);
    let asset = duplicate["assets"][0].clone();
    duplicate["assets"].as_array_mut().unwrap().push(asset);
    documents.push(duplicate);
    let mut pending = release("v1.2.3", false);
    pending["assets"][0]["state"] = json!("new");
    documents.push(pending);
    let mut missing = release("v1.2.3", false);
    missing["assets"] = json!([]);
    documents.push(missing);
    documents.push(release("v1.2.4", false));
    documents.push(release("v1.2.3", true));
    for document in documents {
        let http = ScriptedTransport::new().answering(ScriptedReply::json(&document.to_string()));
        let (outcome, files) = install_with(&http, &trogonai_harness_upgrade::Target::stable("v1.2.3").unwrap());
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
    for artifact_ref in ["../v1.2.3", "v1.2.3/elsewhere", "v1.2.4", " v1.2.3 "] {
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
    let url = format!("{REPO}/releases/download/v1.2.3/trogonai-test.tar.gz");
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
    let http =
        archive_replies(ScriptedTransport::new().answering(ScriptedReply::json(&release("v1.2.3", false).to_string())));
    let files = MemoryFileSystem::new().with_file("/install/trogonai", "previous executable");
    let processes = SilentExtraction(std::sync::atomic::AtomicBool::new(false));
    let environment = trogonai_harness_host::MapEnvironment::new().with("TMPDIR", "/scratch");
    let cancel = trogonai_harness_host::CancelToken::new();
    let target = trogonai_harness_upgrade::Target::stable("v1.2.3").unwrap();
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
        assert_eq!(request.url, format!("{API}/releases/latest"));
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
    assert_eq!(
        http.sent()[0].url,
        "https://api.github.com/repos/TrogonStack/trogonai/releases/latest"
    );
    http.assert_consumed();
}
