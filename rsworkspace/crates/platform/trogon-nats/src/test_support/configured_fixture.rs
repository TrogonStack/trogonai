use std::collections::BTreeSet;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt as _, OpenOptionsExt as _};
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

use serde::Serialize;
use sha2::{Digest as _, Sha256};
use testcontainers_modules::nats::Nats;
use testcontainers_modules::testcontainers::{
    ContainerAsync, ContainerRequest, ImageExt as _,
    bollard::{Docker, models::ContainerInspectResponse},
    core::{IntoContainerPort as _, client::docker_client_instance},
    runners::AsyncRunner as _,
};
use trogon_std::env::{ReadEnv as _, SystemEnv};
use trogon_std::secret_string::SecretString;

use crate::{NatsAuth, NatsConfig, NatsTls, connect_once};

use super::{
    CONNECT_TIMEOUT, ConfiguredFixtureStartupError, NATS_CLIENT_PORT, NATS_IMAGE_TAG, READY_TIMEOUT, START_TIMEOUT,
    TestServer, failed_start, image, start_retries::start_with_retries,
};

const LABEL: &str = "trogonai.fixture";
#[cfg(unix)]
const DEFAULT_DOCKER_HOST: &str = "unix:///var/run/docker.sock";

struct PasswordEnvironmentValue {
    password: SecretString,
    configuration: SecretString,
}

impl PasswordEnvironmentValue {
    fn new(password: SecretString) -> Result<Self, ConfiguredFixtureError> {
        let mut configuration = String::with_capacity(password.as_str().len() + 2);
        configuration.push('"');
        for character in password.as_str().chars() {
            match character {
                '"' => configuration.push_str("\\\""),
                '\\' => configuration.push_str("\\\\"),
                '\t' => configuration.push_str("\\t"),
                '\n' => configuration.push_str("\\n"),
                '\r' => configuration.push_str("\\r"),
                value if value.is_ascii_control() => {
                    const HEX: &[u8; 16] = b"0123456789abcdef";
                    let value = value as u8;
                    configuration.push_str("\\x");
                    configuration.push(char::from(HEX[usize::from(value >> 4)]));
                    configuration.push(char::from(HEX[usize::from(value & 15)]));
                }
                value => configuration.push(value),
            }
        }
        configuration.push('"');
        Ok(Self {
            password,
            configuration: SecretString::new(configuration).map_err(|_| ConfiguredFixtureError::Configuration)?,
        })
    }
}

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum ConfiguredFixtureError {
    #[error("invalid configured NATS fixture inputs")]
    Configuration,
    #[error("configured NATS fixture startup failed: {0}")]
    Startup(#[from] ConfiguredFixtureStartupError),
    #[error("configured NATS fixture ownership or loopback binding could not be verified")]
    Ownership,
    #[error("configured NATS fixture administrator authentication or readiness failed")]
    Authentication,
}

#[derive(Clone, Serialize)]
pub struct ConfiguredFixtureOwnership {
    pub schema: &'static str,
    pub container_id: String,
    pub image_id: String,
    pub requested_image: String,
    pub fixture: String,
    pub host_ip: String,
    pub host_port: u16,
    pub container_port: u16,
    pub config_sha256: String,
    pub environment_names: Vec<String>,
}

pub(super) struct ConfiguredFixture {
    fixture: String,
    config_sha256: String,
    environment_names: Vec<String>,
}

pub(super) async fn start(
    configuration: &str,
    environment: Vec<(String, SecretString)>,
    admin_auth: NatsAuth,
    fixture_name: &str,
) -> Result<TestServer, ConfiguredFixtureError> {
    let suffix = fixture_name
        .strip_prefix("nats-role-fixture-")
        .ok_or(ConfiguredFixtureError::Configuration)?;
    if suffix.len() != 32
        || !suffix
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        || configuration.len() > 131_072
        || configuration.is_empty()
        || matches!(admin_auth, NatsAuth::None)
    {
        return Err(ConfiguredFixtureError::Configuration);
    }
    let mut names = BTreeSet::new();
    for (name, _) in &environment {
        if !name.starts_with("TROGON_SANDBOX_TEST_NATS_")
            || !name.ends_with("_PASSWORD")
            || !name.bytes().all(|byte| byte.is_ascii_uppercase() || byte == b'_')
            || !names.insert(name.clone())
        {
            return Err(ConfiguredFixtureError::Configuration);
        }
    }
    let environment = environment
        .into_iter()
        .map(|(name, password)| PasswordEnvironmentValue::new(password).map(|value| (name, value)))
        .collect::<Result<Vec<_>, _>>()?;
    let diagnostic_path = SystemEnv
        .var_os("TROGON_SANDBOX_TEST_NATS_STARTUP_DIAGNOSTIC_PATH")
        .map(PathBuf::from);
    if let Some(path) = &diagnostic_path {
        let mode = std::env::args_os().nth(1);
        if !matches!(mode.as_deref(), Some(value) if value == OsStr::new("--auth-fixture-preflight-only") || value == OsStr::new("--nats-role-preflight-only"))
        {
            return Err(ConfiguredFixtureError::Configuration);
        }
        let root = PathBuf::from(
            SystemEnv
                .var_os("TROGON_SANDBOX_TEST_CUSTODY_ROOT")
                .ok_or(ConfiguredFixtureError::Configuration)?,
        );
        if !root.is_absolute()
            || root.canonicalize().ok().as_ref() != Some(&root)
            || path != &root.join("nats-startup-diagnostic.json")
        {
            return Err(ConfiguredFixtureError::Configuration);
        }
    }
    let diagnostic_secrets = if diagnostic_path.is_some() {
        environment
            .iter()
            .map(|(_, value)| value.password.clone())
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    local_docker_configuration()?;
    let configured = ConfiguredFixture {
        fixture: fixture_name.to_owned(),
        config_sha256: Sha256::digest(configuration.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        environment_names: names.into_iter().collect(),
    };
    let started = start_container(|| request(configuration, &environment, fixture_name));
    let container = match started.await {
        Ok(container) => container,
        Err(error) => {
            if let Some(path) = diagnostic_path {
                let logs = error.redacted_startup_logs(&diagnostic_secrets);
                if let Err(failure) = retain_startup_diagnostic(&path, &error, logs) {
                    tracing::warn!(kind = ?failure.kind(), "configured NATS startup diagnostic was not retained");
                }
            }
            return Err(error.into());
        }
    };
    let host = container
        .get_host()
        .await
        .map_err(|_| ConfiguredFixtureError::Ownership)?
        .to_string();
    if !matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]") {
        return Err(ConfiguredFixtureError::Ownership);
    }
    let selected = ownership(&container, &configured).await?;
    let address = format!("127.0.0.1:{}", selected.host_port);
    let config = NatsConfig::new(vec![address.clone()], admin_auth.clone()).with_tls(NatsTls::Disabled);
    let administrator = connect_once(&config, admin_auth.clone(), CONNECT_TIMEOUT)
        .await
        .map_err(|_| ConfiguredFixtureError::Authentication)?;
    administrator
        .flush()
        .await
        .map_err(|_| ConfiguredFixtureError::Authentication)?;
    Ok(TestServer {
        container,
        _network: None,
        address,
        diagnostics: None,
        admin_auth,
        configured: Some(configured),
    })
}

fn request(
    configuration: &str,
    environment: &[(String, PasswordEnvironmentValue)],
    fixture_name: &str,
) -> ContainerRequest<Nats> {
    let request = image(["--jetstream", "--config", "/etc/nats/role.conf"])
        .with_startup_timeout(START_TIMEOUT)
        .with_container_name(fixture_name)
        .with_label(LABEL, fixture_name)
        .with_copy_to("/etc/nats/role.conf", configuration.as_bytes().to_vec())
        .with_mapped_port(0, NATS_CLIENT_PORT.tcp())
        .with_host_config_modifier(|host| {
            host.publish_all_ports = Some(false);
            if let Some(bindings) = host.port_bindings.as_mut() {
                for mappings in bindings.values_mut().flatten() {
                    for mapping in mappings {
                        mapping.host_ip = Some("127.0.0.1".to_owned());
                    }
                }
            }
        });
    environment.iter().fold(request, |request, (name, value)| {
        request.with_env_var(name, value.configuration.as_str())
    })
}

/// Retried like the brokers, under the same name: a failed attempt's container is removed before the next.
async fn start_container(
    build: impl Fn() -> ContainerRequest<Nats>,
) -> Result<ContainerAsync<Nats>, ConfiguredFixtureStartupError> {
    start_with_retries("start configured NATS fixture", || {
        failed_start::start_or_remove(build(), |request| request.start())
    })
    .await
    .map_err(ConfiguredFixtureStartupError::from)
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "the fixture records a single redacted failure document matching the external test runner schema"
    )
)]
fn retain_startup_diagnostic(
    path: &Path,
    error: &ConfiguredFixtureStartupError,
    logs: Option<String>,
) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options.open(path)?;
    let diagnostic = serde_json::json!({"schema":"native-role-nats-startup-diagnostic-v1", "stage":error.stage().to_string(), "redacted_logs":logs, "text_limit_bytes":16_384});
    serde_json::to_writer(&file, &diagnostic).map_err(io::Error::other)?;
    file.sync_all()
}

pub(super) async fn ownership(
    container: &ContainerAsync<Nats>,
    configured: &ConfiguredFixture,
) -> Result<ConfiguredFixtureOwnership, ConfiguredFixtureError> {
    let docker = docker_client_instance()
        .await
        .map_err(|_| ConfiguredFixtureError::Ownership)?;
    let inspected = inspect(&docker, container.id()).await?;
    let expected_image = format!("nats:{NATS_IMAGE_TAG}");
    let selected_config = inspected.config.as_ref().ok_or(ConfiguredFixtureError::Ownership)?;
    if inspected.id.as_deref() != Some(container.id())
        || inspected.name.as_deref().and_then(|name| name.strip_prefix('/')) != Some(configured.fixture.as_str())
        || !selected_config
            .image
            .as_deref()
            .is_some_and(|image| is_requested_image(image, &expected_image))
        || selected_config.labels.as_ref().and_then(|labels| labels.get(LABEL)) != Some(&configured.fixture)
        || inspected.state.as_ref().and_then(|state| state.running) != Some(true)
    {
        return Err(ConfiguredFixtureError::Ownership);
    }
    let image_id = inspected.image.ok_or(ConfiguredFixtureError::Ownership)?;
    if image_id.len() != 71
        || !image_id.starts_with("sha256:")
        || !image_id[7..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(ConfiguredFixtureError::Ownership);
    }
    let ports = inspected
        .network_settings
        .and_then(|settings| settings.ports)
        .ok_or(ConfiguredFixtureError::Ownership)?;
    let mappings = ports
        .get("4222/tcp")
        .and_then(Option::as_ref)
        .ok_or(ConfiguredFixtureError::Ownership)?;
    if mappings.len() != 1 || ports.values().filter_map(Option::as_ref).map(Vec::len).sum::<usize>() != 1 {
        return Err(ConfiguredFixtureError::Ownership);
    }
    let binding = &mappings[0];
    if binding.host_ip.as_deref() != Some("127.0.0.1") {
        return Err(ConfiguredFixtureError::Ownership);
    }
    let host_port = binding
        .host_port
        .as_deref()
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .ok_or(ConfiguredFixtureError::Ownership)?;
    Ok(ConfiguredFixtureOwnership {
        schema: "configured-nats-fixture-ownership-v1",
        container_id: container.id().to_owned(),
        image_id,
        requested_image: expected_image,
        fixture: configured.fixture.clone(),
        host_ip: "127.0.0.1".to_owned(),
        host_port,
        container_port: NATS_CLIENT_PORT,
        config_sha256: configured.config_sha256.clone(),
        environment_names: configured.environment_names.clone(),
    })
}

/// Bounded here because bollard waits two minutes for a reply, and for its body without end.
async fn inspect(docker: &Docker, id: &str) -> Result<ContainerInspectResponse, ConfiguredFixtureError> {
    tokio::time::timeout(READY_TIMEOUT, docker.inspect_container(id, None))
        .await
        .map_err(|_| ConfiguredFixtureError::Ownership)?
        .map_err(|_| ConfiguredFixtureError::Ownership)
}

/// Docker records the image reference as requested; Podman records the short name it resolved, which for an
/// official Docker Hub image is the fully qualified `docker.io/library/` form. Both name the same image.
fn is_requested_image(recorded: &str, requested: &str) -> bool {
    recorded == requested || recorded.strip_prefix("docker.io/library/") == Some(requested)
}

#[cfg(unix)]
fn local_docker_configuration() -> Result<(), ConfiguredFixtureError> {
    // Bazel runs tests with an empty environment, so an unset variable means the
    // default socket testcontainers itself falls back to.
    let host = match SystemEnv.var_os("DOCKER_HOST") {
        None => DEFAULT_DOCKER_HOST.to_owned(),
        Some(host) => host.into_string().map_err(|_| ConfiguredFixtureError::Configuration)?,
    };
    let socket = host
        .strip_prefix("unix://")
        .map(std::path::Path::new)
        .filter(|path| path.is_absolute())
        .ok_or(ConfiguredFixtureError::Configuration)?;
    if !std::fs::metadata(socket).is_ok_and(|metadata| metadata.file_type().is_socket()) {
        return Err(ConfiguredFixtureError::Configuration);
    }
    let home = SystemEnv.var_os("HOME").ok_or(ConfiguredFixtureError::Configuration)?;
    if std::path::Path::new(&home)
        .join(".testcontainers.properties")
        .try_exists()
        .map_err(|_| ConfiguredFixtureError::Configuration)?
    {
        return Err(ConfiguredFixtureError::Configuration);
    }
    if SystemEnv
        .var_os("TESTCONTAINERS_HOST_OVERRIDE")
        .is_some_and(|host| !matches!(host.to_str(), Some("localhost" | "127.0.0.1" | "::1" | "[::1]")))
    {
        return Err(ConfiguredFixtureError::Configuration);
    }
    Ok(())
}

#[cfg(not(unix))]
fn local_docker_configuration() -> Result<(), ConfiguredFixtureError> {
    Err(ConfiguredFixtureError::Configuration)
}
