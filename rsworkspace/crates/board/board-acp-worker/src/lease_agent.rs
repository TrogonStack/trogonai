//! The lease program of a sandboxed task: it runs as the sandbox's process
//! and serves the agent's ACP stdio on a loopback port, which the sandbox
//! worker forwards to the Board worker's host.
//!
//! Each connection gets its own agent process, started when the connection
//! sends its first bytes. A connection that closes without sending anything
//! is the Board worker probing whether the sandbox is ready, and starts no
//! agent.

#[cfg(test)]
mod tests;

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tracing::{info, warn};
use trogon_std::env::ReadEnv;

use crate::constants::{
    AGENT_COMMAND_ENV, AGENT_PORT_ENV, COPY_BUFFER, DEFAULT_AGENT_COMMAND, DEFAULT_AGENT_PORT, DEFAULT_SEARCH_PATH,
};

/// The agent process to start for each connection. It starts in the lease
/// program's directory; the session the worker opens names the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl AgentCommand {
    /// Split a whitespace-separated command line.
    pub fn parse(line: &str) -> Result<Self> {
        let mut words = line.split_whitespace().map(str::to_owned);
        let Some(program) = words.next() else {
            bail!("the agent command is empty");
        };
        Ok(Self {
            program,
            args: words.collect(),
        })
    }
}

/// The port and agent command from the lease's environment, which is the
/// only input a lease program gets.
pub fn settings_from_env(env: &impl ReadEnv) -> Result<(u16, AgentCommand)> {
    let port = match env.var(AGENT_PORT_ENV) {
        Ok(raw) => raw
            .trim()
            .parse()
            .with_context(|| format!("{AGENT_PORT_ENV} is not a port: {raw:?}"))?,
        Err(_) => DEFAULT_AGENT_PORT,
    };
    let line = env
        .var(AGENT_COMMAND_ENV)
        .unwrap_or_else(|_| DEFAULT_AGENT_COMMAND.to_owned());
    let mut command = AgentCommand::parse(&line)?;
    let search = env.var("PATH").unwrap_or_else(|_| DEFAULT_SEARCH_PATH.to_owned());
    command.program = find_program(&command.program, &search);
    Ok((port, command))
}

/// `program` as a path: a bare name is looked up in `search`. A sandbox may
/// start its program without `PATH`, and the default search then leaves out
/// `/usr/local/bin`, where the agent is installed next to the lease program.
/// A file that is not executable is skipped, as a shell's search does. A name
/// not found is returned as is, so starting it reports the problem.
fn find_program(program: &str, search: &str) -> String {
    if program.contains('/') {
        return program.to_owned();
    }
    std::env::split_paths(search)
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
        .map_or_else(|| program.to_owned(), |found| found.to_string_lossy().into_owned())
}

#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &std::path::Path) -> bool {
    path.is_file()
}

/// Serve the agent on `127.0.0.1:port` until the process is stopped.
pub async fn serve_on(port: u16, command: AgentCommand) -> Result<()> {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .await
        .with_context(|| format!("listen on 127.0.0.1:{port}"))?;
    info!(port, agent = %command.program, "Serving the agent");
    serve(listener, command).await
}

/// Serve the agent to every connection `listener` accepts.
pub async fn serve(listener: TcpListener, command: AgentCommand) -> Result<()> {
    loop {
        let (stream, _) = listener.accept().await.context("accept a connection")?;
        let command = command.clone();
        tokio::spawn(async move {
            if let Err(error) = serve_connection(stream, &command).await {
                warn!(error = format!("{error:#}"), "Agent connection ended with an error");
            }
        });
    }
}

async fn serve_connection(mut stream: TcpStream, command: &AgentCommand) -> Result<()> {
    stream.set_nodelay(true)?;
    let mut first = vec![0; COPY_BUFFER];
    let count = stream.read(&mut first).await?;
    if count == 0 {
        return Ok(());
    }
    first.truncate(count);
    let mut agent = Command::new(&command.program);
    agent
        .args(&command.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    let mut child = agent
        .spawn()
        .with_context(|| format!("start the agent `{}`", command.program))?;
    let mut stdin = child.stdin.take().context("the agent has no stdin")?;
    let mut stdout = child.stdout.take().context("the agent has no stdout")?;
    let (mut reader, mut writer) = stream.into_split();
    let upstream = async move {
        stdin.write_all(&first).await?;
        tokio::io::copy(&mut reader, &mut stdin).await?;
        // Dropping stdin hands the agent its end of input.
        Ok::<_, io::Error>(())
    };
    let downstream = async move {
        tokio::io::copy(&mut stdout, &mut writer).await?;
        writer.shutdown().await
    };
    // The agent's output ending ends the connection; the client closing its
    // side only closes the agent's input, so its last replies still go out.
    let (up, down) = tokio::join!(upstream, downstream);
    let status = child.wait().await?;
    info!(%status, "The agent exited");
    up.and(down).context("copy between the connection and the agent")
}
