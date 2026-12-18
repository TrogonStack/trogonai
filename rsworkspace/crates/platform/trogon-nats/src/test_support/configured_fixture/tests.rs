use testcontainers_modules::testcontainers::core::{
    error::{TestcontainersError, WaitContainerError},
    logs::WaitLogError,
};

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
        let error = super::ConfiguredFixtureStartupError::from(TestcontainersError::WaitContainer(
            WaitContainerError::WaitLog(WaitLogError::EndOfStream(vec![bytes::Bytes::from(raw)])),
        ));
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
