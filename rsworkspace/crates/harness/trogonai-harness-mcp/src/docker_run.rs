//! Injecting a private container-id file into direct `docker run` launches.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use trogonai_harness_host::entropy::Entropy;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::fs::{FileSystem, FsError};
use trogonai_harness_host::process::{Command, ExitStatus, ProcessOutput, ProcessSpawn};
use trogonai_harness_host::trace::Tracer;

mod constants;
pub use constants::{CLEANUP_TIMEOUT, MAX_CONTAINER_ID_BYTES};

/// A launch argv, optionally rewritten to carry a private cidfile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    /// The argv the child should be started with.
    pub argv: Vec<String>,
    cleanup: Option<Cleanup>,
}

impl Prepared {
    /// Takes the cleanup hook out, leaving the prepared argv behind.
    #[must_use]
    pub fn take_cleanup(&mut self) -> Option<Cleanup> {
        self.cleanup.take()
    }
}

/// What to run after a docker-backed stdio server exits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleanup {
    docker_command: String,
    cidfile_path: String,
    environ: Option<BTreeMap<String, String>>,
}

impl Cleanup {
    /// Removes the container named in the cidfile, then deletes the cidfile.
    ///
    /// Every failure is logged and ignored, because cleanup runs on shutdown
    /// paths that must not fail the caller.
    pub async fn run(&self, files: &dyn FileSystem, processes: &dyn ProcessSpawn, tracer: &Tracer) {
        let cidfile = Path::new(&self.cidfile_path);
        let container_id = match read_container_id(files, cidfile).await {
            Ok(id) => id,
            Err(ReadContainerIdError::NotFound) => {
                let _ = files.remove(cidfile).await;
                return;
            }
            Err(error) => {
                tracer.log(
                    "mcp",
                    &format!("docker MCP cleanup skipped unreadable cidfile err={error:?}"),
                );
                let _ = files.remove(cidfile).await;
                return;
            }
        };

        let mut command = Command::new(&self.docker_command)
            .arg("rm")
            .arg("-f")
            .arg(&container_id)
            .timeout(CLEANUP_TIMEOUT);
        if let Some(environ) = &self.environ {
            command = command.with_only(environ.clone());
        }

        let output = match processes.run(command).await {
            Ok(output) => output,
            Err(error) => {
                tracer.log("mcp", &format!("docker MCP cleanup failed err={error}"));
                let _ = files.remove(cidfile).await;
                return;
            }
        };

        if !output.status.is_success() {
            tracer.log(
                "mcp",
                &format!("docker MCP cleanup failed term={}", format_exit(&output)),
            );
            let _ = files.remove(cidfile).await;
            return;
        }

        tracer.log("mcp", "docker MCP container cleanup complete");
        let _ = files.remove(cidfile).await;
    }
}

/// Why a cidfile could not be read into a container id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadContainerIdError {
    /// Nothing was there to read.
    NotFound,
    /// The file was present but did not name a plausible container id.
    Invalid,
}

/// Rewrites a direct `docker run` argv to inject one private `--cidfile`.
///
/// When the argv is not a bare docker run, already names a cidfile, or no
/// absolute temporary directory is available, the original argv is returned
/// unchanged and no cleanup is registered.
#[must_use]
pub fn prepare(argv: &[String], entropy: &dyn Entropy, environment: &dyn Environment) -> Prepared {
    if !is_direct_docker_run(argv) || has_cidfile(argv) {
        return Prepared {
            argv: argv.to_vec(),
            cleanup: None,
        };
    }

    let Some(temp_root) = temporary_root(environment) else {
        return Prepared {
            argv: argv.to_vec(),
            cleanup: None,
        };
    };
    if !Path::new(&temp_root).is_absolute() {
        return Prepared {
            argv: argv.to_vec(),
            cleanup: None,
        };
    }

    let temp_root = temp_root.trim_end_matches(['/', '\\']).to_owned();
    let nonce_hex = random_hex(entropy, 16);
    let cidfile_path = format!("{temp_root}/trogonai-mcp-{nonce_hex}.cid");
    let docker_command = argv[0].clone();

    let mut owned_argv = Vec::with_capacity(argv.len() + 2);
    owned_argv.push(argv[0].clone());
    owned_argv.push(argv[1].clone());
    owned_argv.push("--cidfile".to_owned());
    owned_argv.push(cidfile_path.clone());
    owned_argv.extend_from_slice(&argv[2..]);

    Prepared {
        argv: owned_argv,
        cleanup: Some(Cleanup {
            docker_command,
            cidfile_path,
            environ: None,
        }),
    }
}

/// Reads a bounded hexadecimal container id from `path`.
///
/// # Errors
///
/// Returns [`ReadContainerIdError::NotFound`] when the file is missing and
/// [`ReadContainerIdError::Invalid`] when it is unreadable or not plausible.
pub async fn read_container_id(files: &dyn FileSystem, path: &Path) -> Result<String, ReadContainerIdError> {
    let bytes = match files.read_prefix(path, MAX_CONTAINER_ID_BYTES).await {
        Ok(bytes) => bytes,
        Err(FsError::NotFound(_)) => return Err(ReadContainerIdError::NotFound),
        Err(_) => return Err(ReadContainerIdError::Invalid),
    };

    let id = bytes
        .iter()
        .copied()
        .map(char::from)
        .collect::<String>()
        .trim_matches(|character| matches!(character, ' ' | '\t' | '\r' | '\n'))
        .to_owned();

    if !(12..=64).contains(&id.len()) || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ReadContainerIdError::Invalid);
    }

    Ok(id)
}

fn is_direct_docker_run(argv: &[String]) -> bool {
    if argv.len() < 2 || argv[1] != "run" {
        return false;
    }
    let command = Path::new(&argv[0])
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    command.eq_ignore_ascii_case("docker") || command.eq_ignore_ascii_case("docker.exe")
}

fn has_cidfile(argv: &[String]) -> bool {
    argv.iter()
        .skip(2)
        .any(|arg| arg == "--cidfile" || arg.starts_with("--cidfile="))
}

fn temporary_root(environment: &dyn Environment) -> Option<String> {
    environment
        .var("TMPDIR")
        .or_else(|| environment.var("TEMP"))
        .or_else(|| environment.var("TMP"))
        .or_else(|| Some("/tmp".to_owned()))
}

fn random_hex(entropy: &dyn Entropy, byte_count: usize) -> String {
    let mut bytes = vec![0_u8; byte_count];
    entropy.fill(&mut bytes);
    trogonai_harness_types::hex::encode(&bytes)
}

fn format_exit(output: &ProcessOutput) -> String {
    match output.status {
        ExitStatus::Code(code) => format!("exited({code})"),
        ExitStatus::Signal(signal) => format!("signal({signal})"),
    }
}

#[cfg(test)]
mod tests;
