use std::{
    collections::BTreeMap,
    io::{Read as _, Write as _},
    path::Path,
};

use anyhow::{Context as _, Result, ensure};
use serde::Deserialize;
use tokio::process::Command;
use trogon_nats::{CredentialValue, NatsAuth, test_support::JetStreamTestServer};
use trogon_std::{
    env::{EnumerateEnv as _, ReadEnv as _, SystemEnv},
    secret_string::SecretString,
};

#[path = "nats_role_wire.rs"]
mod wire;

#[derive(Clone, Copy)]
pub enum Role {
    Bootstrap,
    Broker,
    Gateway,
    Worker,
    Untrusted,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Self::Bootstrap => "bootstrap",
            Self::Broker => "broker",
            Self::Gateway => "gateway",
            Self::Worker => "worker",
            Self::Untrusted => "untrusted",
        }
    }

    fn password_name(self) -> String {
        format!("TROGON_SANDBOX_TEST_NATS_{}_PASSWORD", self.name().to_ascii_uppercase())
    }

    pub(super) fn password(self) -> Result<SecretString> {
        let value = SystemEnv
            .var(&self.password_name())
            .map_err(|_| anyhow::anyhow!("missing NATS role credential"))?;
        role_password(value)
    }
}

fn role_password(value: String) -> Result<SecretString> {
    // NATS parses bare environment substitutions as scalars; a letter prefix prevents numeric coercion.
    ensure!(
        (32..=128).contains(&value.len())
            && value.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && value.bytes().all(|byte| byte.is_ascii_alphanumeric()),
        "invalid NATS role credential"
    );
    SecretString::new(value).map_err(|_| anyhow::anyhow!("invalid NATS role credential"))
}

fn read_policy(reader: impl std::io::Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::io::Read::take(reader, 131_073)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow::anyhow!("cannot read NATS role policy"))?;
    ensure!(
        !bytes.is_empty() && bytes.len() <= 131_072,
        "invalid NATS role policy size"
    );
    Ok(bytes)
}

pub fn enabled() -> Result<bool> {
    match SystemEnv.var_os("TROGON_SANDBOX_TEST_NATS_ROLE_MODE") {
        None => Ok(false),
        Some(value) if value == "1" => Ok(true),
        Some(_) => anyhow::bail!("invalid NATS role fixture opt-in"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    schema: String,
    worker_id: String,
    roles: BTreeMap<String, Permissions>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Permissions {
    password_env: String,
    publish: Vec<String>,
    subscribe: Vec<String>,
}

fn subjects(values: &[String]) -> Result<String> {
    let mut unique = std::collections::BTreeSet::new();
    for value in values {
        ensure!(
            value.bytes().all(|byte| byte.is_ascii_graphic())
                && !matches!(value.as_str(), ">" | "$JS.API.>")
                && unique.insert(value),
            "invalid NATS role subject grant"
        );
        let tokens: Vec<_> = value.split('.').collect();
        ensure!(
            tokens.iter().any(|token| !matches!(*token, "*" | ">")),
            "invalid NATS role subject grant"
        );
        let broad_api_grant = matches!(
            tokens.as_slice(),
            ["$JS" | "*", ">"] | ["$JS" | "*", "API" | "*", "*" | ">", ..]
        );
        ensure!(!broad_api_grant, "invalid NATS role subject grant");
        for (index, token) in tokens.iter().enumerate() {
            ensure!(
                !token.is_empty()
                    && !token
                        .chars()
                        .any(|c| c.is_whitespace() || matches!(c, '\"' | '\\' | ',' | '{' | '}' | '[' | ']')),
                "invalid NATS role subject grant"
            );
            ensure!(!token.contains('*') || *token == "*", "invalid NATS role subject grant");
            ensure!(
                !token.contains('>') || (*token == ">" && index + 1 == tokens.len()),
                "invalid NATS role subject grant"
            );
        }
    }
    Ok(if values.is_empty() {
        "{ deny: [\">\"] }".to_owned()
    } else {
        format!("{{ allow: {} }}", serde_json::to_string(values)?)
    })
}

fn configuration(dir: &Path) -> Result<String> {
    let path = SystemEnv
        .var_os("TROGON_SANDBOX_TEST_NATS_ROLE_POLICY")
        .context("missing pinned NATS role policy")?;
    let expected = SystemEnv
        .var("TROGON_SANDBOX_TEST_NATS_ROLE_POLICY_SHA256")
        .map_err(|_| anyhow::anyhow!("missing NATS role policy digest"))?;
    ensure!(
        expected.len() == 64
            && expected
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
        "invalid NATS role policy digest"
    );
    let file = std::fs::File::open(path).map_err(|_| anyhow::anyhow!("cannot read NATS role policy"))?;
    let bytes = read_policy(file)?;
    let mut snapshot = tempfile::NamedTempFile::new_in(dir)?;
    snapshot.write_all(&bytes)?;
    let actual = trogon_sandbox_darwin_runtime::digest_boot_file(snapshot.path())?;
    ensure!(
        actual.as_str() == format!("sha256:{expected}"),
        "NATS role policy digest mismatch"
    );
    let policy: Policy = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid NATS role policy"))?;
    ensure!(
        policy.schema == "native-nats-role-policy-v1" && policy.worker_id == "transport-worker",
        "invalid NATS role policy identity"
    );
    let roles = [
        Role::Bootstrap,
        Role::Broker,
        Role::Gateway,
        Role::Untrusted,
        Role::Worker,
    ];
    ensure!(policy.roles.len() == roles.len(), "invalid NATS role policy principals");
    let mut users = Vec::new();
    for role in roles {
        let row = policy.roles.get(role.name()).context("missing NATS role principal")?;
        ensure!(
            row.password_env == role.password_name(),
            "invalid NATS role password reference"
        );
        users.push(format!(
            "{{ user: {}, password: ${}, permissions: {{ publish: {}, subscribe: {} }} }}",
            serde_json::to_string(role.name())?,
            row.password_env,
            subjects(&row.publish)?,
            subjects(&row.subscribe)?
        ));
    }
    Ok(format!("authorization {{ users: [\n{}\n] }}\n", users.join(",\n")))
}

pub async fn start(dir: &Path) -> Result<JetStreamTestServer> {
    if !enabled()? {
        return Ok(JetStreamTestServer::start().await);
    }
    ensure!(
        SystemEnv.var_os("TROGON_SANDBOX_TEST_SPICEDB_ENDPOINT").is_some()
            && SystemEnv.var_os("TROGON_SANDBOX_TEST_SPICEDB_TOKEN").is_some(),
        "NATS role fixture requires actual SpiceDB authorization"
    );
    start_configured(dir).await
}

pub async fn preflight_only(dir: &Path) -> Result<()> {
    ensure!(enabled()?, "NATS role preflight requires explicit role opt-in");
    let server = start_configured(dir).await?;
    super::capture_fixture_custody(&server).await?;
    super::qualify_fixture(&server).await?;
    drop(server);
    Ok(())
}

async fn start_configured(dir: &Path) -> Result<JetStreamTestServer> {
    ensure!(
        SystemEnv.var_os("TROGON_SANDBOX_TEST_CUSTODY_ROOT").is_some(),
        "NATS role fixture requires private custody"
    );
    let fixture = SystemEnv
        .var("TROGON_SANDBOX_TEST_NATS_FIXTURE_NAME")
        .map_err(|_| anyhow::anyhow!("missing NATS role fixture identity"))?;
    let config = configuration(dir)?;
    let environment = [
        Role::Bootstrap,
        Role::Broker,
        Role::Gateway,
        Role::Worker,
        Role::Untrusted,
    ]
    .into_iter()
    .map(|role| Ok((role.password_name(), role.password()?)))
    .collect::<Result<Vec<_>>>()?;
    ensure!(
        environment
            .iter()
            .enumerate()
            .all(|(index, (_, value))| environment[..index]
                .iter()
                .all(|(_, prior)| prior.as_str() != value.as_str())),
        "NATS role credentials must be distinct"
    );
    let auth = NatsAuth::UserPassword {
        user: Role::Bootstrap.name().to_owned(),
        password: CredentialValue::Literal(Role::Bootstrap.password()?),
    };
    JetStreamTestServer::start_configured(&config, environment, auth, &fixture)
        .await
        .map_err(Into::into)
}

pub fn url(address: &str, role: Role) -> Result<SecretString> {
    if !enabled()? {
        return SecretString::new(format!("nats://{address}")).map_err(Into::into);
    }
    SecretString::new(format!(
        "nats://{}:{}@{address}",
        role.name(),
        role.password()?.as_str()
    ))
    .map_err(Into::into)
}

pub fn isolate(command: &mut Command) -> Result<()> {
    if !enabled()? {
        return Ok(());
    }
    for (name, _) in SystemEnv.vars_os() {
        let key = name.to_string_lossy();
        if key.starts_with("TROGON_SANDBOX_TEST_NATS_")
            || key.starts_with("NATS_")
            || key.starts_with("SANDBOX_NATS_")
            || key.starts_with("TROGON_SANDBOX_NATS_")
            || key.starts_with("SPICEDB_")
            || key.starts_with("TROGON_SANDBOX_TEST_SPICEDB_")
            || matches!(
                key.as_ref(),
                "SANDBOX_DISPATCH_SIGNING_KEY" | "SANDBOX_PREVIEW_SIGNING_KEYS"
            )
        {
            command.env_remove(name);
        }
    }
    Ok(())
}

pub fn worker_connection(command: &mut Command, address: &str) -> Result<()> {
    isolate(command)?;
    if enabled()? {
        command.env("TROGON_SANDBOX_NATS_URL", url(address, Role::Worker)?.as_str());
    } else {
        command.arg("--nats-url").arg(format!("nats://{address}"));
    }
    Ok(())
}

pub async fn preflight(server: &JetStreamTestServer) -> Result<Option<serde_json::Value>> {
    if !enabled()? {
        return Ok(None);
    }
    let receipt = tokio::time::timeout(std::time::Duration::from_secs(60), wire::qualify(server))
        .await
        .context("NATS role preflight exceeded its bound")??;
    Ok(Some(receipt))
}

pub fn validate_source(dir: &Path) -> Result<serde_json::Value> {
    let config = configuration(dir)?;
    wire::validate_parser()?;
    ensure!(
        subjects(&[])? == "{ deny: [\">\"] }",
        "empty NATS permissions must deny explicitly"
    );
    for invalid in [
        ">",
        "$JS.API.>",
        "$JS.>",
        "*.>",
        "sandbox.>.tail",
        "sandbox.",
        "sandbox..tail",
        "sandbox.x*",
        "sandbox. name",
    ] {
        ensure!(
            subjects(&[invalid.to_owned()]).is_err(),
            "invalid NATS role subject was accepted"
        );
    }
    let mut snapshot = tempfile::NamedTempFile::new_in(dir)?;
    snapshot.write_all(config.as_bytes())?;
    let digest = trogon_sandbox_darwin_runtime::digest_boot_file(snapshot.path())?;
    Ok(
        serde_json::json!({"schema":"native-nats-role-source-validation-v1", "policy_validated":true, "typed_permission_parser_validated":true, "empty_permissions_explicit_deny":true, "config_sha256":digest.as_str().strip_prefix("sha256:").context("invalid role configuration digest")?}),
    )
}

#[cfg(test)]
#[path = "nats_role_fixture/tests.rs"]
mod regression_tests;
