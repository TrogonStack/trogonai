use trogonai_harness_host::memory::{FixedExecutable, ScriptedReply, ScriptedTransport};

use super::*;
use crate::fixture::{
    ARCHIVE, Fixture, NEWER_BINARY, OLDER_BINARY, PUBLISHED_VERSION, digest_of, serving_an_archive, serving_archives,
};

fn request<'a>(target: &'a Target, cdn: &'a CdnBase, installation: Installation) -> InstallRequest<'a> {
    InstallRequest {
        target,
        cdn,
        temp_prefix: "trogonai-upgrade",
        progress: None,
        cancel: None,
        installation,
    }
}

fn published() -> Target {
    Target::stable(PUBLISHED_VERSION).expect("a target")
}

fn platform() -> &'static str {
    PLATFORM.expect("trogonai-agent publishes for the platform its own tests run on")
}

/// A `tar` that refuses, for the install that has to stop after downloading.
struct FailingTar;

#[async_trait::async_trait]
impl trogonai_harness_host::ProcessSpawn for FailingTar {
    async fn run(
        &self,
        _command: trogonai_harness_host::Command,
    ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        Ok(trogonai_harness_host::ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: trogonai_harness_host::ExitStatus::Code(2),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }
}

#[test]
fn an_install_puts_the_unpacked_binary_where_the_running_one_was() {
    let fixture = Fixture::new(serving_an_archive());
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();

    futures_executor::block_on(install(
        &fixture.host(),
        &request(&published(), &cdn, Installation::Replace),
    ))
    .expect("an install");

    assert_eq!(fixture.installed(), Some(NEWER_BINARY.to_owned()));
}

struct ProbedBinary<'a> {
    tar: &'a crate::fixture::UnpackingTar,
    output: trogonai_harness_host::ProcessOutput,
}

#[async_trait::async_trait]
impl ProcessSpawn for ProbedBinary<'_> {
    async fn run(
        &self,
        command: trogonai_harness_host::Command,
    ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        if command.program == "tar" {
            self.tar.run(command).await
        } else {
            assert_eq!(command.args, ["--version"]);
            Ok(self.output.clone())
        }
    }
}

fn extracted_binary_is_rejected(output: trogonai_harness_host::ProcessOutput, installation: Installation) {
    let fixture = Fixture::new(serving_an_archive());
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();
    let processes = ProbedBinary {
        tar: &fixture.tar,
        output,
    };
    let mut host = fixture.host();
    host.processes = &processes;

    let outcome = futures_executor::block_on(install(&host, &request(&published(), &cdn, installation)));

    assert!(outcome.is_err(), "an invalid extracted binary was installed");
    assert_eq!(fixture.installed(), Some(OLDER_BINARY.to_owned()));
    assert!(fixture.user_data_is_untouched());
    assert!(!fixture.files.paths().iter().any(|path| path.starts_with("/scratch")));
}

fn failed_probe() -> trogonai_harness_host::ProcessOutput {
    trogonai_harness_host::ProcessOutput {
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
        status: trogonai_harness_host::ExitStatus::Code(1),
        stdout: Vec::new(),
        stderr: b"invalid executable".to_vec(),
    }
}

fn wrong_version() -> trogonai_harness_host::ProcessOutput {
    trogonai_harness_host::ProcessOutput {
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
        status: trogonai_harness_host::ExitStatus::Code(0),
        stdout: b"0.2.10\n".to_vec(),
        stderr: Vec::new(),
    }
}

#[test]
fn a_failed_extracted_binary_probe_preserves_the_old_replace_install() {
    extracted_binary_is_rejected(failed_probe(), Installation::Replace);
}

#[test]
fn a_failed_extracted_binary_probe_preserves_the_old_atomic_install() {
    extracted_binary_is_rejected(failed_probe(), Installation::Atomic);
}

#[test]
fn an_extracted_binary_with_the_wrong_version_preserves_the_old_replace_install() {
    extracted_binary_is_rejected(wrong_version(), Installation::Replace);
}

#[test]
fn an_extracted_binary_with_the_wrong_version_preserves_the_old_atomic_install() {
    extracted_binary_is_rejected(wrong_version(), Installation::Atomic);
}

#[test]
fn malformed_extracted_binary_version_output_never_replaces_either_installation() {
    for installation in [Installation::Replace, Installation::Atomic] {
        for stdout in [b"trogonai-agent unknown\n".to_vec(), vec![0xff]] {
            extracted_binary_is_rejected(
                trogonai_harness_host::ProcessOutput {
                    completeness: trogonai_harness_host::OutputCompleteness::Complete,
                    status: trogonai_harness_host::ExitStatus::Code(0),
                    stdout,
                    stderr: Vec::new(),
                },
                installation,
            );
        }
    }
}

#[test]
fn cancelling_the_binary_probe_preserves_both_installations_and_cleans_scratch() {
    struct CancelProbe<'a>(&'a dyn ProcessSpawn);
    #[async_trait::async_trait]
    impl ProcessSpawn for CancelProbe<'_> {
        async fn run(
            &self,
            command: Command,
        ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
            self.0.run(command).await
        }

        async fn run_cancellable(
            &self,
            command: Command,
            cancel: &CancelToken,
        ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
            if command.program == "tar" {
                return self.0.run_cancellable(command, cancel).await;
            }
            assert_eq!(command.args, ["--version"]);
            cancel.cancel();
            Err(trogonai_harness_host::ProcessError::Cancelled)
        }
    }
    for installation in [Installation::Replace, Installation::Atomic] {
        let fixture = Fixture::new(serving_an_archive());
        let cancel = CancelToken::new();
        let processes = CancelProbe(&fixture.tar);
        let mut host = fixture.host();
        host.processes = &processes;
        let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();
        let target = published();
        let mut install_request = request(&target, &cdn, installation);
        install_request.cancel = Some(&cancel);
        assert_eq!(
            futures_executor::block_on(install(&host, &install_request)),
            Err(UpgradeError::Cancelled)
        );
        assert_eq!(fixture.installed(), Some(OLDER_BINARY.to_owned()));
        assert!(fixture.user_data_is_untouched());
        assert!(!fixture.files.paths().iter().any(|path| path.starts_with("/scratch")));
    }
}

#[test]
fn an_install_asks_for_the_artifact_and_its_digest_under_the_release_it_named() {
    let fixture = Fixture::new(serving_an_archive());
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();

    futures_executor::block_on(install(
        &fixture.host(),
        &request(&published(), &cdn, Installation::Replace),
    ))
    .expect("an install");

    let sent = fixture.http.sent();
    assert_eq!(
        sent[0].url,
        format!(
            "http://127.0.0.1:43123/trogonai-agent@v0.2.11/trogonai-{}.tar.gz",
            platform()
        )
    );
    assert_eq!(
        sent[1].url,
        format!(
            "http://127.0.0.1:43123/trogonai-agent@v0.2.11/trogonai-{}.tar.gz.sha256",
            platform()
        )
    );
}

#[test]
fn temporary_work_goes_under_the_directory_the_environment_names() {
    let fixture = Fixture::new(serving_an_archive());
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();

    futures_executor::block_on(install(
        &fixture.host(),
        &request(&published(), &cdn, Installation::Replace),
    ))
    .expect("an install");

    assert_eq!(
        fixture.tar.seen()[0].args[3],
        "/scratch/trogonai-upgrade-0a0a0a0a0a0a0a0a"
    );
}

#[test]
fn an_install_that_finished_leaves_nothing_of_its_temporary_work_behind() {
    let fixture = Fixture::new(serving_an_archive());
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();

    futures_executor::block_on(install(
        &fixture.host(),
        &request(&published(), &cdn, Installation::Replace),
    ))
    .expect("an install");

    assert!(!fixture.files.paths().iter().any(|path| path.starts_with("/scratch")));
}

#[test]
fn an_install_that_could_not_reach_the_archive_still_clears_its_temporary_work() {
    let fixture = Fixture::new(ScriptedTransport::new().answering(ScriptedReply::new(404)));
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();

    let error = futures_executor::block_on(install(
        &fixture.host(),
        &request(&published(), &cdn, Installation::Replace),
    ))
    .expect_err("a download that failed");

    assert_eq!(error, UpgradeError::DownloadFailed);
    assert!(!fixture.files.paths().iter().any(|path| path.starts_with("/scratch")));
}

#[test]
fn an_archive_that_is_not_what_was_published_never_reaches_the_running_binary() {
    let http = ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(b"something else entirely"))
        .answering(ScriptedReply::new(200).body(format!("{}  trogonai.tar.gz\n", digest_of(ARCHIVE)).as_bytes()));
    let fixture = Fixture::new(http);
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();

    assert_eq!(
        futures_executor::block_on(install(
            &fixture.host(),
            &request(&published(), &cdn, Installation::Replace),
        )),
        Err(UpgradeError::ChecksumMismatch)
    );
    assert_eq!(fixture.installed(), Some(OLDER_BINARY.to_owned()));
}

#[test]
fn an_install_somebody_stopped_leaves_the_running_binary_alone() {
    let fixture = Fixture::new(serving_an_archive());
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();
    let target = published();
    let cancel = CancelToken::new();
    cancel.cancel();

    let outcome = futures_executor::block_on(install(
        &fixture.host(),
        &InstallRequest {
            cancel: Some(&cancel),
            ..request(&target, &cdn, Installation::Atomic)
        },
    ));

    assert_eq!(outcome, Err(UpgradeError::Cancelled));
    assert_eq!(fixture.installed(), Some(OLDER_BINARY.to_owned()));
}

#[test]
fn a_host_that_will_not_say_where_trogonai_is_stops_after_unpacking_and_before_replacing() {
    let mut fixture = Fixture::new(serving_an_archive());
    fixture.executable = FixedExecutable::unknown();
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();

    assert_eq!(
        futures_executor::block_on(install(
            &fixture.host(),
            &request(&published(), &cdn, Installation::Replace),
        )),
        Err(UpgradeError::SelfExeNotFound)
    );
    assert_eq!(fixture.installed(), Some(OLDER_BINARY.to_owned()));
}

#[test]
fn an_atomic_install_leaves_nothing_beside_the_binary_it_replaced() {
    let fixture = Fixture::new(serving_an_archive());
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();

    futures_executor::block_on(install(
        &fixture.host(),
        &request(&published(), &cdn, Installation::Atomic),
    ))
    .expect("an install");

    assert_eq!(fixture.installed(), Some(NEWER_BINARY.to_owned()));
    assert!(
        !fixture
            .files
            .paths()
            .iter()
            .any(|path| { path.to_string_lossy().starts_with("/usr/local/bin/trogonai.tmp.") })
    );
}

#[test]
fn an_install_on_a_host_trogonai_publishes_no_build_for_is_refused_before_anything_is_fetched() {
    let fixture = Fixture::new(serving_an_archive());
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();

    let outcome = futures_executor::block_on(install_for_platform(
        &fixture.host(),
        &request(&published(), &cdn, Installation::Replace),
        None,
    ));

    assert_eq!(outcome, Err(UpgradeError::UnsupportedPlatform));
    assert!(fixture.http.sent().is_empty());
    assert_eq!(fixture.installed(), Some(OLDER_BINARY.to_owned()));
    assert!(fixture.user_data_is_untouched());
}

#[test]
fn installing_the_build_that_was_replaced_puts_it_back() {
    let fixture = Fixture::new(serving_archives(2));
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();

    futures_executor::block_on(install(
        &fixture.host(),
        &request(&published(), &cdn, Installation::Atomic),
    ))
    .expect("an install");
    assert_eq!(fixture.installed(), Some(NEWER_BINARY.to_owned()));

    fixture.tar.unpacks(OLDER_BINARY);
    futures_executor::block_on(install(
        &fixture.host(),
        &request(&published(), &cdn, Installation::Atomic),
    ))
    .expect("a rollback");

    assert_eq!(fixture.installed(), Some(OLDER_BINARY.to_owned()));
    assert!(fixture.user_data_is_untouched());
}

#[test]
fn an_install_that_could_not_unpack_the_archive_leaves_the_running_binary_alone() {
    let fixture = Fixture::new(serving_an_archive());
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();
    let failing = FailingTar;
    let mut host = fixture.host();
    host.processes = &failing;

    let outcome = futures_executor::block_on(install(&host, &request(&published(), &cdn, Installation::Atomic)));

    assert_eq!(outcome, Err(UpgradeError::ExtractionFailed));
    assert_eq!(fixture.installed(), Some(OLDER_BINARY.to_owned()));
    assert!(fixture.user_data_is_untouched());
}

#[test]
fn neither_way_of_installing_touches_the_sessions_and_settings_under_the_profile() {
    for installation in [Installation::Replace, Installation::Atomic] {
        let fixture = Fixture::new(serving_an_archive());
        let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();

        futures_executor::block_on(install(&fixture.host(), &request(&published(), &cdn, installation)))
            .expect("an install");

        assert_eq!(fixture.installed(), Some(NEWER_BINARY.to_owned()));
        assert!(
            fixture.user_data_is_untouched(),
            "{installation:?} wrote through the profile root: {:?}",
            fixture.user_data()
        );
    }
}

#[test]
fn an_install_somebody_stopped_leaves_the_sessions_and_settings_alone() {
    let fixture = Fixture::new(serving_an_archive());
    let cdn = CdnBase::from_override("http://127.0.0.1:43123").unwrap();
    let target = published();
    let cancel = CancelToken::new();
    cancel.cancel();

    let outcome = futures_executor::block_on(install(
        &fixture.host(),
        &InstallRequest {
            cancel: Some(&cancel),
            ..request(&target, &cdn, Installation::Atomic)
        },
    ));

    assert_eq!(outcome, Err(UpgradeError::Cancelled));
    assert!(fixture.user_data_is_untouched());
}
