#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use std::fs;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use async_nats::jetstream;
use serde::Deserialize;
use tempfile::TempDir;
use trogon_std::env::{ReadEnv, SystemEnv};

struct Process {
    child: Child,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Server {
    _process: Process,
    storage: TempDir,
    context: jetstream::Context,
}

#[derive(Deserialize)]
struct Ports {
    nats: Vec<String>,
}

impl Server {
    pub async fn start() -> Self {
        Self::start_at(tempfile::tempdir().unwrap()).await
    }

    #[allow(dead_code)]
    pub async fn restart(self) -> Self {
        let Self {
            _process,
            storage,
            context,
        } = self;
        drop(context);
        drop(_process);
        Self::start_at(storage).await
    }

    async fn start_at(storage: TempDir) -> Self {
        let log_path = storage.path().join("startup.log");
        let log = fs::File::create(&log_path).unwrap();
        let executable = SystemEnv
            .var_os("BOARD_TEST_NATS_SERVER")
            .unwrap_or_else(|| "nats-server".into());
        let child = Command::new(executable)
            .args(["-js", "-a", "127.0.0.1", "-p", "-1", "-sd"])
            .arg(storage.path())
            .arg("--ports_file_dir")
            .arg(storage.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .expect("start nats-server with JetStream support");
        let ports_file = storage.path().join(format!("nats-server_{}.ports", child.id()));
        let mut process = Process { child };
        let client = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(status) = process.child.try_wait().unwrap() {
                    panic!(
                        "test NATS server exited during startup: {status}\n{}",
                        fs::read_to_string(&log_path).unwrap_or_default()
                    );
                }
                if let Ok(data) = fs::read(&ports_file)
                    && let Ok(ports) = serde_json::from_slice::<Ports>(&data)
                    && let Some(url) = ports.nats.first()
                    && let Ok(client) = async_nats::connect(url.as_str()).await
                {
                    break client;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("test NATS server ready in ten seconds");
        Self {
            _process: process,
            storage,
            context: jetstream::new(client),
        }
    }

    pub async fn jetstream(&self) -> jetstream::Context {
        self.context.clone()
    }
}
