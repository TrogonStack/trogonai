//! Tests for the native upgrade flow.

use std::path::Path;

use async_trait::async_trait;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedExecutable, FixedTimer, MemoryFileSystem, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::{
    Capabilities, Command, ExitStatus, FileSystem, MapEnvironment, NoSecretStore, NoUrlOpener, ProcessError,
    ProcessOutput, ProcessSpawn,
};

use super::*;

struct ReleaseProcess {
    files: MemoryFileSystem,
    reported_version: &'static str,
}

#[async_trait]
impl ProcessSpawn for ReleaseProcess {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        if command.program == "tar" {
            assert_eq!(command.args[0], "-xzf");
            self.files
                .write(
                    &Path::new(&command.args[3]).join("trogonai"),
                    b"the verified newer binary",
                )
                .await
                .expect("extraction writes into the installer scratch directory");
            Ok(ProcessOutput {
                completeness: trogonai_harness_host::OutputCompleteness::Complete,
                status: ExitStatus::Code(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        } else {
            assert_eq!(command.args, ["--version"]);
            assert_eq!(command.timeout, Some(Duration::from_secs(10)));
            Ok(ProcessOutput {
                completeness: trogonai_harness_host::OutputCompleteness::Complete,
                status: ExitStatus::Code(0),
                stdout: format!("{}\n", self.reported_version).into_bytes(),
                stderr: Vec::new(),
            })
        }
    }
}

/// The stable tag listing and the release it names, for the published `0.2.11`.
fn published_release() -> (String, String) {
    let tag = "trogonai-agent@v0.2.11";
    let platform = trogonai_harness_upgrade::PLATFORM.expect("native fixture has a published platform");
    let assets: Vec<_> = [
        format!("trogonai-{platform}.tar.gz"),
        format!("trogonai-{platform}.tar.gz.sha256"),
    ]
    .into_iter()
    .map(|name| {
        serde_json::json!({
            "browser_download_url": format!(
                "{}/releases/download/trogonai-agent%40v0.2.11/{name}",
                trogonai_harness_upgrade::CDN_BASE
            ),
            "name": name,
            "state": "uploaded",
        })
    })
    .collect();
    let tags = serde_json::json!([{ "ref": format!("refs/tags/{tag}") }]).to_string();
    let release = serde_json::json!({
        "tag_name": tag,
        "draft": false,
        "prerelease": false,
        "assets": assets,
    })
    .to_string();
    (tags, release)
}

pub fn release_host(reported_version: &'static str) -> (OwnedHost, MemoryFileSystem, Arc<ScriptedTransport>) {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let files = MemoryFileSystem::new().with_directory("/installed");
    futures_executor::block_on(files.write(Path::new("/installed/trogonai"), b"old binary"))
        .expect("the installed binary exists");
    let (tags, release) = published_release();
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::json(&tags))
            .answering(ScriptedReply::json(&release))
            .answering(ScriptedReply::json(&release))
            .answering(ScriptedReply::new(200).body(b""))
            .answering(
                ScriptedReply::new(200)
                    .body(b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  trogonai.tar.gz\n"),
            ),
    );
    let host = Host::builder(
        Capabilities::current(),
        clock,
        Arc::new(files.clone()),
        http.clone(),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
    .with_process(Arc::new(ReleaseProcess {
        files: files.clone(),
        reported_version,
    }))
    .build();
    (
        OwnedHost {
            host,
            entropy: Arc::new(FixedEntropy::zeroed()),
            environment: Arc::new(MapEnvironment::new()),
            executable: Arc::new(FixedExecutable::at("/installed/trogonai")),
            timer,
        },
        files,
        http,
    )
}

/// Like [`release_host`], except the archive download never finishes: the
/// scripted reply for the `.tar.gz` asset exhausts its chunks and then
/// returns `Poll::Pending` forever, standing in for a peer that stopped
/// answering mid-transfer. Confirmed safe to race against: `cancellable`
/// (`fetch.rs`) is a `futures_util::future::select` against
/// `CancelToken::cancelled()`, a real waker-registering future, so a body
/// that never completes does not need to ever be polled again once the
/// cancel side wins.
pub fn release_host_with_stalled_download(
    reported_version: &'static str,
) -> (OwnedHost, MemoryFileSystem, Arc<ScriptedTransport>) {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let files = MemoryFileSystem::new().with_directory("/installed");
    futures_executor::block_on(files.write(Path::new("/installed/trogonai"), b"old binary"))
        .expect("the installed binary exists");
    let (tags, release) = published_release();
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::json(&tags))
            .answering(ScriptedReply::json(&release))
            .answering(ScriptedReply::json(&release))
            .answering(ScriptedReply::new(200).pending_body()),
    );
    let host = Host::builder(
        Capabilities::current(),
        clock,
        Arc::new(files.clone()),
        http.clone(),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
    .with_process(Arc::new(ReleaseProcess {
        files: files.clone(),
        reported_version,
    }))
    .build();
    (
        OwnedHost {
            host,
            entropy: Arc::new(FixedEntropy::zeroed()),
            environment: Arc::new(MapEnvironment::new()),
            executable: Arc::new(FixedExecutable::at("/installed/trogonai")),
            timer,
        },
        files,
        http,
    )
}

pub fn wait_for_state(upgrade: &AutoUpgrade, expected: trogonai_harness_upgrade::State) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while upgrade.state() != expected && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(upgrade.state(), expected);
}

#[test]
fn the_native_release_fixture_satisfies_the_public_owned_release_contract() {
    let upgrade = AutoUpgrade::new();
    let (owned, files, http) = release_host("0.2.11");
    let host = UpgradeHost {
        http: owned.host.http(),
        files: owned.host.files(),
        processes: owned.host.process().unwrap(),
        entropy: owned.entropy.as_ref(),
        environment: owned.environment.as_ref(),
        executable: owned.executable.as_ref(),
        timer: owned.timer.as_ref(),
    };
    futures_executor::block_on(upgrade.run_once(&host, &CurrentBuild::new(Channel::Stable, "0.2.10", "")));
    assert_eq!(upgrade.state(), trogonai_harness_upgrade::State::Ready);
    assert_eq!(
        files.snapshot("/installed/trogonai").as_deref(),
        Some("the verified newer binary")
    );
    http.assert_consumed();
}

#[test]
fn a_native_worker_installs_a_verified_update_without_requesting_a_relaunch() {
    let runtime = Runtime::default();
    let upgrade = Arc::new(AutoUpgrade::new());
    let (host, files, http) = release_host("0.2.11");
    runtime
        .start(
            Arc::clone(&upgrade),
            CurrentBuild::new(Channel::Stable, "0.2.10", ""),
            Channel::Stable,
            host,
        )
        .expect("a native worker starts with owned host capabilities");
    wait_for_state(&upgrade, trogonai_harness_upgrade::State::Ready);
    let platform = trogonai_harness_upgrade::PLATFORM.unwrap();
    assert_eq!(
        http.sent()
            .iter()
            .map(|request| request.url.clone())
            .collect::<Vec<_>>(),
        [
            "https://api.github.com/repos/TrogonStack/trogonai/git/matching-refs/tags/trogonai-agent@v".to_owned(),
            "https://api.github.com/repos/TrogonStack/trogonai/releases/tags/trogonai-agent@v0.2.11".to_owned(),
            "https://api.github.com/repos/TrogonStack/trogonai/releases/tags/trogonai-agent@v0.2.11".to_owned(),
            format!(
                "https://github.com/TrogonStack/trogonai/releases/download/trogonai-agent%40v0.2.11/trogonai-{platform}.tar.gz"
            ),
            format!(
                "https://github.com/TrogonStack/trogonai/releases/download/trogonai-agent%40v0.2.11/trogonai-{platform}.tar.gz.sha256"
            ),
        ],
    );
    http.assert_consumed();
    assert_eq!(
        futures_executor::block_on(files.read(Path::new("/installed/trogonai")))
            .expect("the installed file remains readable"),
        b"the verified newer binary"
    );
    assert!(upgrade.take_relaunch_request().is_none());
    runtime.stop();
    assert!(runtime.join.lock().unwrap().is_none());
}

#[test]
fn a_failed_native_probe_does_not_advertise_an_available_update() {
    struct FailedProbeTimer {
        fast: Arc<dyn Timer>,
        upgrade: Arc<AutoUpgrade>,
        retry_entered: AtomicBool,
    }

    #[async_trait]
    impl Timer for FailedProbeTimer {
        async fn sleep(&self, duration: Duration) {
            if self.upgrade.state() == trogonai_harness_upgrade::State::Failed {
                self.retry_entered.store(true, Ordering::SeqCst);
                while !self.upgrade.stopped() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            } else {
                self.fast.sleep(duration).await;
            }
        }
    }

    let runtime = Runtime::default();
    let upgrade = Arc::new(AutoUpgrade::new());
    let (mut host, files, http) = release_host("0.2.99");
    let timer = Arc::new(FailedProbeTimer {
        fast: Arc::clone(&host.timer),
        upgrade: Arc::clone(&upgrade),
        retry_entered: AtomicBool::new(false),
    });
    host.timer = timer.clone();
    runtime
        .start(
            Arc::clone(&upgrade),
            CurrentBuild::new(Channel::Stable, "0.2.10", ""),
            Channel::Stable,
            host,
        )
        .expect("the background worker starts");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !timer.retry_entered.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        timer.retry_entered.load(Ordering::SeqCst),
        "the worker entered its retry wait after the failed probe"
    );
    assert_eq!(upgrade.state(), trogonai_harness_upgrade::State::Failed);
    runtime.stop();
    assert!(upgrade.stopped());
    assert!(runtime.join.lock().unwrap().is_none());
    http.assert_consumed();
    assert_eq!(http.sent().len(), 5);
    assert_eq!(upgrade.status_label(), "upgrade failed");
    assert!(upgrade.take_relaunch_request().is_none());
    assert_eq!(
        futures_executor::block_on(files.read(Path::new("/installed/trogonai")))
            .expect("the old installation remains readable"),
        b"old binary"
    );
}

#[test]
fn a_cancelled_native_worker_does_not_download_or_replace_the_installation() {
    let runtime = Runtime::default();
    let upgrade = Arc::new(AutoUpgrade::new());
    let (mut host, files, http) = release_host("0.2.11");
    struct ObservedTimer(AtomicBool);
    #[async_trait]
    impl Timer for ObservedTimer {
        async fn sleep(&self, duration: Duration) {
            self.0.store(true, Ordering::SeqCst);
            std::thread::sleep(duration);
        }
    }
    let timer = Arc::new(ObservedTimer(AtomicBool::new(false)));
    host.timer = timer.clone();
    runtime
        .start(
            Arc::clone(&upgrade),
            CurrentBuild::new(Channel::Stable, "0.2.10", ""),
            Channel::Stable,
            host,
        )
        .expect("the background worker starts");
    let deadline = Instant::now() + Duration::from_secs(1);
    while !timer.0.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(timer.0.load(Ordering::SeqCst), "the worker reached its initial delay");
    runtime.stop();
    assert!(upgrade.stopped());
    assert!(runtime.join.lock().unwrap().is_none());
    assert!(http.sent().is_empty());
    assert!(upgrade.take_relaunch_request().is_none());
    assert_eq!(upgrade.state(), trogonai_harness_upgrade::State::Idle);
    assert_eq!(
        futures_executor::block_on(files.read(Path::new("/installed/trogonai")))
            .expect("the old installation remains readable"),
        b"old binary"
    );
}

/// Proves that `entry::mod::shutdown`'s first call, `self.upgrade.stop()`,
/// is bounded against a real non-cooperating download peer. The archive
/// download never yields another byte once it starts, yet `Runtime::stop`
/// still returns within its 1500ms join-poll bound plus slack, because
/// stopping the `AutoUpgrade` cancels the token the stalled read is raced
/// against rather than waiting for the read itself to resolve.
#[test]
fn a_native_upgrade_stop_is_bounded_against_a_download_that_never_finishes() {
    let runtime = Runtime::default();
    let upgrade = Arc::new(AutoUpgrade::new());
    let (host, files, http) = release_host_with_stalled_download("0.2.11");
    runtime
        .start(
            Arc::clone(&upgrade),
            CurrentBuild::new(Channel::Stable, "0.2.10", ""),
            Channel::Stable,
            host,
        )
        .expect("a native worker starts with owned host capabilities");
    wait_for_state(&upgrade, trogonai_harness_upgrade::State::Downloading);

    let started = Instant::now();
    runtime.stop();
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(2),
        "stop must be bounded even against a stalled download, took {elapsed:?}"
    );
    assert!(upgrade.stopped());
    assert!(
        runtime.join.lock().unwrap().is_none(),
        "a worker that could not be joined in time must still be released, not leaked as a handle"
    );
    assert_eq!(
        futures_executor::block_on(files.read(Path::new("/installed/trogonai")))
            .expect("the old installation remains readable"),
        b"old binary",
        "a cancelled download must never install a half-received archive"
    );
    let _ = http;
}
