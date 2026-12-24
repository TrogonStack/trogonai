use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use trogon_key_custody::default_key::KEY_CUSTODY_DEFAULT_KEY_STREAM;
use trogon_key_custody::{KEY_CUSTODY_STREAM, KeyCustodyRead, KeyCustodyStoreConfig};

use super::nats::KEY_CUSTODY_USER;
use super::{FixtureResult, ManagedProcess, ManagedProcessSpec, NativeProcessProvisioning, fixture_error};

pub struct KeyCustodyProcess {
    process: ManagedProcess,
    ready_file: PathBuf,
}

#[derive(Deserialize)]
struct Readiness {
    schema: String,
    pid: u32,
    registration_stream: String,
    default_key_stream: String,
}

impl KeyCustodyProcess {
    pub async fn start(binary: &Path, fixture: &NativeProcessProvisioning) -> FixtureResult<Self> {
        let spec = Self::spec(binary, fixture)?;
        let ready_file = fixture.workspace.file("key-custody.ready.json");
        let mut process = ManagedProcess::spawn(
            spec.arg("--ready-file").arg(&ready_file),
            &fixture.workspace,
            "key-custody",
        )?;
        let ready = wait_for_readiness(&mut process, &ready_file).await?;
        if ready.schema != "trogon-key-custody-ready-v1"
            || process.id() != Some(ready.pid)
            || ready.registration_stream != KEY_CUSTODY_STREAM
            || ready.default_key_stream != KEY_CUSTODY_DEFAULT_KEY_STREAM
        {
            return Err(fixture_error(
                "Key Custody returned readiness for a different process or store",
            ));
        }
        KeyCustodyRead::open(fixture.nats.history.clone(), KeyCustodyStoreConfig::default()).await?;
        Ok(Self { process, ready_file })
    }

    fn spec(binary: &Path, fixture: &NativeProcessProvisioning) -> FixtureResult<ManagedProcessSpec> {
        let nats = &fixture.nats;
        let kms = &fixture.openbao.kms;
        let config = json!({
            "version": 1,
            "nats": {
                "servers": [nats.history_nats_url()],
                "authentication": {
                    "type": "user_password",
                    "username": KEY_CUSTODY_USER,
                    "password_file": nats.key_custody_password_file,
                },
                "transport": {"type": "plaintext_loopback"},
                "connect_timeout_ms": 5000,
            },
            "openbao": {
                "address": fixture.openbao.address.as_str(),
                "allow_plaintext_loopback": true,
                "validation": {
                    "role_id": kms.validation.role_id,
                    "secret_id_file": kms.validation.secret_id_file,
                    "token_role": kms.validation_scope.token_role,
                    "token_policy": kms.validation_scope.policy,
                },
                "data_plane": {"workload_jwt_file": kms.data_plane_jwt_file},
                "timeout_ms": 5000,
            },
        });
        let path = fixture
            .workspace
            .write_secret("key-custody.config.json", &config.to_string())?;
        Ok(ManagedProcessSpec::new(std::fs::canonicalize(binary)?)
            .arg("--config")
            .arg(path))
    }

    pub fn id(&self) -> Option<u32> {
        self.process.id()
    }

    #[cfg(unix)]
    pub async fn shutdown(mut self) -> FixtureResult<()> {
        let status = self.process.terminate(Duration::from_secs(15)).await?;
        if !status.success() || self.ready_file.exists() {
            return Err(fixture_error(format!(
                "Key Custody did not shut down cleanly: {status}"
            )));
        }
        Ok(())
    }
}

async fn wait_for_readiness(process: &mut ManagedProcess, file: &Path) -> FixtureResult<Readiness> {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(status) = process.try_wait()? {
                return Err(fixture_error(format!("Key Custody exited before readiness: {status}")));
            }
            match std::fs::read(file) {
                Ok(bytes) => match serde_json::from_slice(&bytes) {
                    Ok(ready) => return Ok(ready),
                    Err(error) if error.is_eof() => {}
                    Err(error) => return Err(error.into()),
                },
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .map_err(|_| fixture_error("Key Custody readiness timed out"))?
}
