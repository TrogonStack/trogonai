use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};

use tokio::net::TcpStream;
use uuid::Uuid;

use super::FixtureResult;

pub struct FixtureWorkspace {
    root: PathBuf,
}

impl FixtureWorkspace {
    pub fn new() -> io::Result<Self> {
        let root = std::env::temp_dir().join(format!("trogon-native-process-acceptance-{}", Uuid::new_v4().simple()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(&root)?;
        Ok(Self { root })
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn write_secret(&self, name: &str, value: &str) -> io::Result<PathBuf> {
        let path = self.file(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&path)?;
        writeln!(file, "{value}")?;
        file.sync_all()?;
        Ok(path)
    }

    fn create_log(&self, name: &str) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        options.open(self.file(name))
    }
}

impl Drop for FixtureWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub struct ManagedProcessSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub current_dir: Option<PathBuf>,
}

impl ManagedProcessSpec {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            current_dir: None,
        }
    }

    pub fn arg(mut self, value: impl Into<OsString>) -> Self {
        self.args.push(value.into());
        self
    }

    pub fn env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }
}

pub struct ManagedProcess {
    child: Option<Child>,
    pub(super) stdout: PathBuf,
    pub(super) stderr: PathBuf,
}

impl ManagedProcess {
    pub fn spawn(spec: ManagedProcessSpec, workspace: &FixtureWorkspace, label: &str) -> io::Result<Self> {
        let label = format!("{label}-{}", Uuid::new_v4().simple());
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .envs(spec.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::from(workspace.create_log(&format!("{label}.stdout.log"))?))
            .stderr(Stdio::from(workspace.create_log(&format!("{label}.stderr.log"))?));
        if let Some(current_dir) = spec.current_dir {
            command.current_dir(current_dir);
        }
        let child = command.spawn()?;
        Ok(Self {
            child: Some(child),
            stdout: workspace.file(&format!("{label}.stdout.log")),
            stderr: workspace.file(&format!("{label}.stderr.log")),
        })
    }

    pub fn id(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child
            .as_mut()
            .ok_or_else(|| io::Error::other("fixture process no longer has a child"))?
            .try_wait()
    }

    #[cfg(unix)]
    pub async fn terminate(&mut self, timeout: Duration) -> FixtureResult<ExitStatus> {
        if let Some(status) = self.try_wait()? {
            return Ok(status);
        }
        let pid = self
            .id()
            .ok_or_else(|| super::fixture_error("fixture process has no PID"))?;
        let sent = Command::new("kill").arg("-TERM").arg(pid.to_string()).status()?;
        if !sent.success() {
            return Err(super::fixture_error("could not terminate the fixture process"));
        }
        tokio::time::timeout(timeout, async {
            loop {
                if let Some(status) = self.try_wait()? {
                    return Ok(status);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .map_err(|_| super::fixture_error("fixture process did not exit after SIGTERM"))?
    }

    pub async fn wait_for_tcp(&mut self, address: &str, timeout: Duration) -> FixtureResult<()> {
        let address = address.to_owned();
        tokio::time::timeout(timeout, async {
            loop {
                if let Some(child) = self.child.as_mut()
                    && let Some(status) = child.try_wait()?
                {
                    return Err(super::fixture_error(format!(
                        "fixture process exited before accepting connections: {status}"
                    )));
                }
                if TcpStream::connect(&address).await.is_ok() {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .map_err(|_| {
            super::fixture_error(format!(
                "fixture process did not listen on {address} within {timeout:?}"
            ))
        })?
    }

    pub fn stop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
}

impl Drop for ManagedProcess {
    fn drop(&mut self) {
        self.stop();
    }
}
