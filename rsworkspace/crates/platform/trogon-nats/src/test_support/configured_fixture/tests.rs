use std::sync::atomic::{AtomicUsize, Ordering};

use testcontainers_modules::testcontainers::ImageExt as _;
use testcontainers_modules::testcontainers::core::{
    IntoContainerPort as _,
    error::{TestcontainersError, WaitContainerError},
    logs::WaitLogError,
};

use crate::test_support::{
    ConfiguredFixtureError, ConfiguredFixtureStartupError, ContainerStartError, NATS_CLIENT_PORT, READY_TIMEOUT,
    failed_start::tests::taken_port, stalled_engine::stalled_engine,
};

fn startup_error(source: TestcontainersError) -> ConfiguredFixtureStartupError {
    ContainerStartError { attempts: 1, source }.into()
}

#[tokio::test]
async fn an_engine_that_never_answers_ends_the_ownership_check_at_its_budget() {
    let docker = stalled_engine().await;
    let started = tokio::time::Instant::now();
    let result = super::inspect(&docker, "stalled").await;

    assert!(matches!(result, Err(ConfiguredFixtureError::Ownership)));
    let waited = started.elapsed();
    assert!(
        (READY_TIMEOUT..READY_TIMEOUT * 2).contains(&waited),
        "waited {waited:?}"
    );
}

#[tokio::test]
async fn a_configured_fixture_keeps_its_name_past_taken_ports() {
    let mut held = Vec::new();
    for _ in 0..5 {
        held.push(taken_port().await);
    }
    let attempts = AtomicUsize::new(0);
    let name = format!("nats-role-fixture-{}", uuid::Uuid::now_v7().simple());

    let _container = super::start_container(|| {
        let request = super::request("port: 4222\n", &[], &name);
        match held.get(attempts.fetch_add(1, Ordering::Relaxed)) {
            Some((_, port)) => request.with_mapped_port(*port, NATS_CLIENT_PORT.tcp()),
            None => request,
        }
    })
    .await
    .expect("start past the taken ports");

    assert!(attempts.load(Ordering::Relaxed) > held.len());
}

#[test]
fn password_environment_value_is_a_quoted_nats_string_and_preserves_raw_password()
-> Result<(), Box<dyn std::error::Error>> {
    for raw in [
        "1e8aaaaaaaa",
        "9e0bbbbbbbb",
        "123456",
        "true",
        "false",
        "$OTHER",
        "public space",
        "public-λ-雪",
    ] {
        let value = super::PasswordEnvironmentValue::new(trogon_std::secret_string::SecretString::new(raw)?)?;
        assert_eq!(value.password.as_str(), raw);
        assert_eq!(value.configuration.as_str(), format!("\"{raw}\""));
    }
    Ok(())
}

#[test]
fn password_environment_value_uses_only_nats_supported_escapes() -> Result<(), Box<dyn std::error::Error>> {
    for (raw, encoded) in [
        ("a\\b\"c", "\"a\\\\b\\\"c\""),
        ("a\tb\nc\rd", "\"a\\tb\\nc\\rd\""),
        ("a\u{1}\u{8}\u{c}\u{7f}b", "\"a\\x01\\x08\\x0c\\x7fb\""),
    ] {
        let value = super::PasswordEnvironmentValue::new(trogon_std::secret_string::SecretString::new(raw)?)?;
        assert_eq!(value.password.as_str(), raw);
        assert_eq!(value.configuration.as_str(), encoded);
    }
    Ok(())
}

#[test]
fn password_environment_value_redacts_raw_and_encoded_startup_logs() -> Result<(), Box<dyn std::error::Error>> {
    for raw_password in ["public123value", "public\\quote\"\u{1}value"] {
        let value = super::PasswordEnvironmentValue::new(trogon_std::secret_string::SecretString::new(raw_password)?)?;
        let raw = format!(
            "failure {} {} end",
            value.password.as_str(),
            value.configuration.as_str()
        );
        let error = startup_error(TestcontainersError::WaitContainer(WaitContainerError::WaitLog(
            WaitLogError::EndOfStream(vec![bytes::Bytes::from(raw)]),
        )));
        let sanitized = error.redacted_startup_logs(std::slice::from_ref(&value.password));
        if raw_password.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            let sanitized = sanitized.ok_or("missing sanitized diagnostic")?;
            assert!(!sanitized.contains(value.password.as_str()));
            assert!(!sanitized.contains(value.configuration.as_str()));
            assert_eq!(sanitized, "failure [REDACTED] \"[REDACTED]\" end");
        } else {
            assert!(sanitized.is_none());
        }
    }
    Ok(())
}

#[test]
fn requested_image_accepts_docker_and_podman_references_only() {
    for recorded in ["nats:2.14.2-alpine", "docker.io/library/nats:2.14.2-alpine"] {
        assert!(super::is_requested_image(recorded, "nats:2.14.2-alpine"), "{recorded}");
    }
    for recorded in [
        "nats:2.14.2",
        "docker.io/nats:2.14.2-alpine",
        "example.com/library/nats:2.14.2-alpine",
        "docker.io/library/docker.io/library/nats:2.14.2-alpine",
        "",
    ] {
        assert!(!super::is_requested_image(recorded, "nats:2.14.2-alpine"), "{recorded}");
    }
}
