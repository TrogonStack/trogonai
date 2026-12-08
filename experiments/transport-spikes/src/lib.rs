//! The barebones "embedded NATS" idea: a Rust process that owns a
//! `nats-server` child process. It picks the ports, writes the config,
//! waits for the server to accept connections, and kills it on drop.
//!
//! The binary comes from `NATS_SERVER_BIN`, or `nats-server` on `PATH`.

use std::{
    net::TcpListener,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use tokio::process::{Child, Command};

pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("free port")
}

#[derive(Clone, Debug)]
pub struct ServerSpec {
    pub name: String,
    pub port: u16,
    pub store_dir: PathBuf,
    /// JetStream domain. Hub and leaf need different ones so each keeps its own JetStream.
    pub domain: Option<String>,
    /// Accept leaf node connections on this port (this server is the hub).
    pub leaf_listen: Option<u16>,
    /// Address the hub advertises to leaves (e.g. a proxy or load balancer in front of it).
    pub leaf_advertise: Option<u16>,
    /// Connect as a leaf node to a hub on this port.
    pub leaf_remote: Option<u16>,
    /// Raw config appended as-is (e.g. an `accounts { ... }` block).
    pub extra: String,
    /// `user:pass` the leaf presents to the hub, and the local account it binds.
    pub leaf_remote_auth: Option<(String, String)>,
    /// `user:pass` that `url()` (and the readiness probe) connects with.
    pub client_auth: Option<String>,
}

impl ServerSpec {
    pub fn new(name: &str, store_root: &Path) -> Self {
        Self {
            name: name.to_string(),
            port: free_port(),
            store_dir: store_root.join(name),
            domain: None,
            leaf_listen: None,
            leaf_advertise: None,
            leaf_remote: None,
            extra: String::new(),
            leaf_remote_auth: None,
            client_auth: None,
        }
    }

    fn render(&self) -> String {
        let mut cfg = format!(
            "server_name: {}\nlisten: 127.0.0.1:{}\njetstream {{\n  store_dir: \"{}\"\n",
            self.name,
            self.port,
            self.store_dir.display()
        );
        if let Some(d) = &self.domain {
            cfg += &format!("  domain: {d}\n");
        }
        cfg += "}\n";
        if let Some(p) = self.leaf_listen {
            cfg += &format!("leafnodes {{\n  listen: 127.0.0.1:{p}\n");
            // Without this, leaves learn the real listen address and bypass a proxy or load balancer.
            if let Some(a) = self.leaf_advertise {
                cfg += &format!("  advertise: 127.0.0.1:{a}\n");
            }
            cfg += "}\n";
        }
        if let Some(p) = self.leaf_remote {
            let (creds, account) = match &self.leaf_remote_auth {
                Some((up, acc)) => (format!("{up}@"), format!(", account: {acc}")),
                None => (String::new(), String::new()),
            };
            cfg += &format!(
                "leafnodes {{\n  reconnect: 1\n  remotes: [ {{ url: \"nats-leaf://{creds}127.0.0.1:{p}\"{account} }} ]\n}}\n"
            );
        }
        cfg += &self.extra;
        cfg
    }
}

pub struct EmbeddedNats {
    pub spec: ServerSpec,
    child: Child,
}

impl EmbeddedNats {
    pub async fn start(spec: ServerSpec) -> Result<Self> {
        std::fs::create_dir_all(&spec.store_dir)?;
        let conf = spec.store_dir.with_extension("conf");
        std::fs::write(&conf, spec.render())?;
        let bin = std::env::var("NATS_SERVER_BIN").unwrap_or_else(|_| "nats-server".into());
        let mut cmd = Command::new(&bin);
        cmd.arg("-c").arg(&conf);
        // SPIKE_LOG_DIR=<dir> keeps each server's debug log, for post-mortems.
        if let Ok(dir) = std::env::var("SPIKE_LOG_DIR") {
            let log = Path::new(&dir).join(format!("{}.log", spec.name));
            cmd.arg("-D").arg("-l").arg(log);
        }
        let child = cmd
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("spawning {bin}"))?;
        let server = Self { spec, child };
        server.wait_ready(Duration::from_secs(10)).await?;
        Ok(server)
    }

    pub fn url(&self) -> String {
        format!("nats://127.0.0.1:{}", self.spec.port)
    }

    /// A client logged in as the spec's `client_auth`, if any.
    pub async fn connect(&self) -> Result<async_nats::Client> {
        self.connect_as(self.spec.client_auth.as_deref()).await
    }

    /// A client logged in as `user:pass` (async-nats ignores a login written into the URL).
    pub async fn connect_as(&self, auth: Option<&str>) -> Result<async_nats::Client> {
        let mut opts = async_nats::ConnectOptions::new();
        if let Some((user, pass)) = auth.and_then(|a| a.split_once(':')) {
            opts = opts.user_and_password(user.into(), pass.into());
        }
        Ok(opts.connect(self.url()).await?)
    }

    async fn wait_ready(&self, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        loop {
            if let Ok(c) = self.connect().await {
                // JetStream answers once its store is loaded.
                if async_nats::jetstream::new(c).query_account().await.is_ok() {
                    return Ok(());
                }
            }
            if start.elapsed() > timeout {
                bail!("{} did not become ready", self.spec.name);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// SIGKILL, to look like a crash or a lost network, not a clean shutdown.
    pub async fn crash(mut self) -> ServerSpec {
        let _ = self.child.kill().await;
        self.spec.clone()
    }
}

pub fn percentiles(mut samples: Vec<Duration>) -> String {
    samples.sort();
    let at = |p: f64| samples[((samples.len() as f64 - 1.0) * p) as usize];
    format!(
        "p50 {:>7.1?}  p99 {:>7.1?}  max {:>7.1?}  (n={})",
        at(0.50),
        at(0.99),
        samples[samples.len() - 1],
        samples.len()
    )
}

/// A TCP proxy that can be cut and restored, to simulate the network between a leaf and its hub.
/// While cut, it drops existing connections and refuses new ones (accepts, then closes).
pub struct Link {
    pub port: u16,
    up: tokio::sync::watch::Sender<bool>,
}

impl Link {
    pub async fn start(target_port: u16) -> Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let (up, _) = tokio::sync::watch::channel(true);
        let tx = up.clone();
        tokio::spawn(async move {
            while let Ok((mut inbound, _)) = listener.accept().await {
                let mut rx = tx.subscribe();
                if !*rx.borrow() {
                    continue; // dropped = closed
                }
                tokio::spawn(async move {
                    let Ok(mut outbound) =
                        tokio::net::TcpStream::connect(("127.0.0.1", target_port)).await
                    else {
                        return;
                    };
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound) => {}
                        _ = rx.wait_for(|up| !*up) => {}
                    }
                });
            }
        });
        Ok(Self { port, up })
    }

    pub fn cut(&self) {
        self.up.send_replace(false);
    }

    pub fn restore(&self) {
        self.up.send_replace(true);
    }
}
