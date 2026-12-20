use std::{
    error::Error as _,
    io::{Error, ErrorKind},
};

use bytes::Bytes;
use testcontainers_modules::testcontainers::{
    bollard::errors::Error as DockerError,
    core::{
        error::{ClientError, ExecError, TestcontainersError, WaitContainerError},
        logs::WaitLogError,
    },
};

use super::ConfiguredFixtureStartupError;
use crate::test_support::{ConfiguredFixtureError, ConfiguredFixtureStartupStageError, ContainerStartError};

fn startup_error(source: TestcontainersError) -> ConfiguredFixtureStartupError {
    ContainerStartError { attempts: 10, source }.into()
}

#[test]
fn the_message_says_how_many_attempts_were_made() {
    let error = startup_error(TestcontainersError::other(Error::other(PRIVATE)));
    assert_eq!(error.to_string(), format!("{} (attempts made: 10)", error.stage));
}

const PRIVATE: &str = "synthetic-private-startup-payload";

fn assert_safe(error: TestcontainersError, expected: ConfiguredFixtureStartupStageError) {
    let error = startup_error(error);
    assert_eq!(error.stage, expected);
    let outer = ConfiguredFixtureError::Startup(error);
    let mut chain: Vec<&(dyn std::error::Error + 'static)> = Vec::new();
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(&outer);
    while let Some(error) = current {
        for text in [
            format!("{error}"),
            format!("{error:?}"),
            format!("{error:#}"),
            format!("{error:#?}"),
        ] {
            assert!(!text.contains(PRIVATE));
        }
        chain.push(error);
        current = error.source();
    }
    assert_eq!(chain.len(), 3);
    assert!(chain[0].is::<ConfiguredFixtureError>());
    assert!(chain[1].is::<ConfiguredFixtureStartupError>());
    assert!(chain[2].is::<ConfiguredFixtureStartupStageError>());
}

#[test]
fn docker_status_is_retained_without_response_text() {
    for (error, expected) in [
        (
            ClientError::CreateContainer(DockerError::DockerResponseServerError {
                status_code: 409,
                message: PRIVATE.into(),
            }),
            ConfiguredFixtureStartupStageError::ContainerCreate(Some(409)),
        ),
        (
            ClientError::StartContainer(DockerError::DockerResponseServerError {
                status_code: 500,
                message: PRIVATE.into(),
            }),
            ConfiguredFixtureStartupStageError::ContainerStart(Some(500)),
        ),
        (
            ClientError::UploadToContainerError(DockerError::DockerResponseServerError {
                status_code: 404,
                message: PRIVATE.into(),
            }),
            ConfiguredFixtureStartupStageError::ContainerUpload(Some(404)),
        ),
    ] {
        assert_safe(error.into(), expected);
    }
}

#[test]
fn readiness_end_of_stream_never_exposes_container_logs() {
    assert_safe(
        WaitContainerError::WaitLog(WaitLogError::EndOfStream(vec![Bytes::from_static(PRIVATE.as_bytes())])).into(),
        ConfiguredFixtureStartupStageError::ReadinessLogEnded,
    );
    assert_safe(
        ExecError::WaitLog(WaitLogError::EndOfStream(vec![Bytes::from_static(PRIVATE.as_bytes())])).into(),
        ConfiguredFixtureStartupStageError::ExecLogEnded,
    );
}

#[test]
fn safe_codes_and_io_kind_survive_without_error_payloads() {
    assert_safe(
        TestcontainersError::Io(Error::new(ErrorKind::PermissionDenied, PRIVATE)),
        ConfiguredFixtureStartupStageError::Io(ErrorKind::PermissionDenied),
    );
    assert_safe(
        WaitContainerError::UnexpectedExitCode {
            expected: 0,
            actual: Some(2),
        }
        .into(),
        ConfiguredFixtureStartupStageError::ReadinessExitCode {
            expected: 0,
            actual: Some(2),
        },
    );
    assert_safe(
        WaitContainerError::StartupTimeout.into(),
        ConfiguredFixtureStartupStageError::ReadinessTimeout,
    );
}

#[test]
fn unknown_causes_remain_private_and_fail_closed() {
    assert_safe(
        TestcontainersError::other(Error::other(PRIVATE)),
        ConfiguredFixtureStartupStageError::Other,
    );
    assert_safe(
        ClientError::InvalidDockerHost(PRIVATE.into()).into(),
        ConfiguredFixtureStartupStageError::DockerHost,
    );
    assert_safe(
        WaitContainerError::HealthCheckNotConfigured(PRIVATE.into()).into(),
        ConfiguredFixtureStartupStageError::ReadinessHealthcheckUnavailable,
    );
}

#[test]
fn original_typed_error_is_retained_privately() {
    let error = startup_error(TestcontainersError::Io(Error::other(PRIVATE)));
    assert!(matches!(error._cause, TestcontainersError::Io(_)));
    assert!(error.source().unwrap().is::<ConfiguredFixtureStartupStageError>());
}

#[test]
fn optional_startup_diagnostic_redacts_split_log_credentials_before_truncation() {
    let secret = trogon_std::secret_string::SecretString::new("SyntheticStartupPrivateValue").unwrap();
    let raw = format!("Server setup failed: {} but diagnostic remains useful", secret.as_str());
    let split = raw.find("Private").unwrap();
    let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
        WaitLogError::EndOfStream(vec![
            Bytes::copy_from_slice(&raw.as_bytes()[..split]),
            Bytes::copy_from_slice(&raw.as_bytes()[split..]),
        ]),
    )));
    let logs = error
        .redacted_startup_logs(&[secret])
        .expect("bounded sanitized startup logs are missing");
    assert!(logs.contains("Server setup failed:"));
    assert!(logs.contains("diagnostic remains useful"));
    assert!(!logs.contains("SyntheticStartupPrivateValue"));
    assert!(logs.contains("[REDACTED]"));
}

#[test]
fn optional_startup_diagnostic_bounds_text_after_redacting_all_roles() {
    let secrets = ["FirstRolePrivateValue", "SecondRolePrivateValue"]
        .map(|value| trogon_std::secret_string::SecretString::new(value).unwrap());
    let raw = format!("{} {} {}", secrets[0].as_str(), secrets[1].as_str(), "n".repeat(70_000));
    let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
        WaitLogError::EndOfStream(vec![Bytes::from(raw)]),
    )));
    let logs = error.redacted_startup_logs(&secrets).unwrap();
    assert!(logs.len() <= 16_384);
    for secret in secrets {
        assert!(!logs.contains(secret.as_str()));
    }
}

#[test]
fn optional_startup_diagnostic_redacts_an_incomplete_final_value() {
    let secret = trogon_std::secret_string::SecretString::new("ThirdRolePrivateValue").unwrap();
    let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
        WaitLogError::EndOfStream(vec![Bytes::from_static(b"failed ThirdRolePri")]),
    )));
    let logs = error.redacted_startup_logs(&[secret]).unwrap();
    assert_eq!(logs, "failed [REDACTED]");
}

#[test]
fn optional_startup_diagnostic_rejects_missing_secrets_and_other_causes() {
    let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
        WaitLogError::EndOfStream(vec![Bytes::from_static(b"private")]),
    )));
    assert!(error.redacted_startup_logs(&[]).is_none());
    let other = startup_error(TestcontainersError::other(Error::other(PRIVATE)));
    assert!(
        other
            .redacted_startup_logs(&[trogon_std::secret_string::SecretString::new("private").unwrap()])
            .is_none()
    );
}

#[test]
fn optional_startup_diagnostic_redacts_the_longest_role_prefix_at_the_tail() {
    let secrets = ["tailFirstRolePrivateValue", "secondPrivateValue"]
        .map(|value| trogon_std::secret_string::SecretString::new(value).unwrap());
    let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
        WaitLogError::EndOfStream(vec![Bytes::from_static(b"failed secondPrivat")]),
    )));
    assert_eq!(error.redacted_startup_logs(&secrets).unwrap(), "failed [REDACTED]");
}

#[test]
fn optional_startup_diagnostic_refuses_credentials_that_log_formats_can_escape() {
    for value in [
        "Synthetic\"Quote",
        "Synthetic\\Slash",
        "Synthetic\nLine",
        "Synthetic\rReturn",
        "Synthetic\tTab",
        "Synthetic\u{7f}Control",
        "SyntheticéUnicode",
        "Synthetic-Punctuation",
    ] {
        let secret = trogon_std::secret_string::SecretString::new(value).unwrap();
        let encoded = format!("{:?}", secret.as_str());
        let raw = format!("subject {encoded} is not a valid subject");
        let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
            WaitLogError::EndOfStream(vec![Bytes::from(raw)]),
        )));
        let safe = trogon_std::secret_string::SecretString::new("p0123456789abcdef").unwrap();
        assert!(error.redacted_startup_logs(&[safe, secret]).is_none());
    }
}

#[test]
fn optional_startup_diagnostic_keeps_the_prefixed_hex_role_password_path() {
    let value = format!("p{}", "a1".repeat(32));
    let secret = trogon_std::secret_string::SecretString::new(value.clone()).unwrap();
    let raw = format!("role credential {value} rejected");
    let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
        WaitLogError::EndOfStream(vec![Bytes::from(raw)]),
    )));
    assert_eq!(
        error.redacted_startup_logs(&[secret]).unwrap(),
        "role credential [REDACTED] rejected"
    );
}

#[test]
fn optional_startup_diagnostic_masks_overlapping_partial_tails_before_full_secrets() {
    for values in [["workerPassword9876", "worker"], ["worker", "workerPassword9876"]] {
        for (prefix, expected) in [
            ("failed ", "failed [REDACTED]"),
            ("workerPassword9876 failed ", "[REDACTED] failed [REDACTED]"),
        ] {
            let secrets = values.map(|value| trogon_std::secret_string::SecretString::new(value).unwrap());
            let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
                WaitLogError::EndOfStream(vec![
                    Bytes::from(format!("{prefix}work")),
                    Bytes::from_static(b"erPasswor"),
                ]),
            )));
            assert_eq!(error.redacted_startup_logs(&secrets).as_deref(), Some(expected));
        }
    }
}

#[test]
fn optional_startup_diagnostic_masks_complete_repetitive_tails() {
    let secrets = ["abab", "ab"].map(|value| trogon_std::secret_string::SecretString::new(value).unwrap());
    let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
        WaitLogError::EndOfStream(vec![Bytes::from_static(b"failed abab")]),
    )));
    assert_eq!(
        error.redacted_startup_logs(&secrets).as_deref(),
        Some("failed [REDACTED]")
    );
}

#[test]
fn optional_startup_diagnostic_masks_intersecting_complete_and_partial_secrets() {
    let first = format!("{}{}", "A".repeat(32), "B".repeat(8));
    let second = format!("{}{}", "B".repeat(8), "C".repeat(32));
    for complete in [false, true] {
        for reverse in [false, true] {
            let mut secrets = [first.clone(), second.clone()]
                .map(|value| trogon_std::secret_string::SecretString::new(value).unwrap());
            if reverse {
                secrets.reverse();
            }
            let raw = if complete {
                format!("failed {}{} then", first, "C".repeat(32))
            } else {
                format!("failed {}{}", first, "C".repeat(10))
            };
            let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
                WaitLogError::EndOfStream(vec![
                    Bytes::copy_from_slice(&raw.as_bytes()[..40]),
                    Bytes::copy_from_slice(&raw.as_bytes()[40..]),
                ]),
            )));
            assert_eq!(
                error.redacted_startup_logs(&secrets).as_deref(),
                Some(if complete {
                    "failed [REDACTED] then"
                } else {
                    "failed [REDACTED]"
                })
            );
        }
    }
}

#[test]
fn optional_startup_diagnostic_preserves_disjoint_markers_and_masks_self_overlap() {
    let secrets = ["ababa", "OtherSecret"].map(|value| trogon_std::secret_string::SecretString::new(value).unwrap());
    for (raw, expected) in [
        ("failed ababababa then", "failed [REDACTED] then"),
        ("failed ababaOtherSecret then", "failed [REDACTED][REDACTED] then"),
        ("failed ababa OtherSecret then", "failed [REDACTED] [REDACTED] then"),
    ] {
        let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
            WaitLogError::EndOfStream(vec![Bytes::from(raw)]),
        )));
        assert_eq!(error.redacted_startup_logs(&secrets).as_deref(), Some(expected));
    }
}
