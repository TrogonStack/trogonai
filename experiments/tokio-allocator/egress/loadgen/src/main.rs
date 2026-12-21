//! Helpers and closed-loop load for trogon-egress-proxy.
//!
//!   egress-loadgen pki <dir>               CA, proxy and agent-1 certificates (30 min, under the 1 h SVID cap)
//!   egress-loadgen provision <nats_url>    the AUDIT and AUDIT_CHECKPOINT streams the proxy writes to
//!   egress-loadgen echo <port>             upstream that echoes every byte
//!   egress-loadgen load <mode> <proxy> <upstream_port> <dir> <conns> <bytes> <warmup_secs> <secs> [pid clk_tck]
//!
//! `connect` mode opens a fresh mTLS connection per operation (full handshake, CONNECT,
//! permit audit, `bytes` echoed through the tunnel, close). `stream` mode keeps one tunnel
//! per worker and times `bytes` round trips through it.
//! `load` prints: ops_per_s p50_ms p99_ms total errors proxy_cpu_ms

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hdrhistogram::Histogram;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose, SanType,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;

const TRUST_DOMAIN: &str = "bench.test";
const ESTABLISHED: &[u8] = b"HTTP/1.1 200 Connection Established\r\n\r\n";

type Error = Box<dyn std::error::Error + Send + Sync>;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let a: Vec<String> = std::env::args().collect();
    match a[1].as_str() {
        "pki" => pki(Path::new(&a[2])),
        "provision" => provision(&a[2]).await,
        "echo" => echo(a[2].parse()?).await,
        "load" => load(&a[2..]).await,
        other => Err(format!("unknown command {other}").into()),
    }
}

fn leaf(params: &mut CertificateParams) {
    let now = std::time::SystemTime::now();
    params.not_before = (now - Duration::from_secs(60)).into();
    params.not_after = (now + Duration::from_secs(1800)).into();
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth, ExtendedKeyUsagePurpose::ClientAuth];
}

fn pki(dir: &Path) -> Result<(), Error> {
    let mut ca = CertificateParams::default();
    ca.distinguished_name = DistinguishedName::new();
    ca.distinguished_name.push(DnType::CommonName, "bench ca");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca = rcgen::CertifiedIssuer::self_signed(ca, KeyPair::generate()?)?;

    let mut server = CertificateParams::new(vec!["localhost".to_owned()])?;
    leaf(&mut server);
    let mut client = CertificateParams::default();
    client.subject_alt_names = vec![SanType::URI(format!("spiffe://{TRUST_DOMAIN}/agent/agent-1").try_into()?)];
    leaf(&mut client);

    std::fs::write(dir.join("ca.pem"), ca.pem())?;
    for (name, params) in [("server", server), ("client", client)] {
        let key = KeyPair::generate()?;
        std::fs::write(dir.join(format!("{name}.pem")), params.signed_by(&key, &ca)?.pem())?;
        std::fs::write(dir.join(format!("{name}.key")), key.serialize_pem())?;
    }
    Ok(())
}

/// The audit streams with the settings trogon_audit::AuditStream requires.
async fn provision(url: &str) -> Result<(), Error> {
    use async_nats::jetstream::stream::{Config, DiscardPolicy, RetentionPolicy, StorageType};
    let js = async_nats::jetstream::new(async_nats::connect(url).await?);
    let audit = ["decision", "credential", "change", "integrity"];
    for (name, kinds) in [("AUDIT", &audit[..]), ("AUDIT_CHECKPOINT", &["checkpoint"][..])] {
        js.create_stream(Config {
            name: name.to_owned(),
            subjects: kinds.iter().map(|k| format!("platform.v1.audit.{k}.>")).collect(),
            storage: StorageType::File,
            retention: RetentionPolicy::Limits,
            discard: DiscardPolicy::New,
            deny_delete: true,
            deny_purge: true,
            duplicate_window: Duration::from_secs(120),
            ..Default::default()
        })
        .await?;
    }
    Ok(())
}

async fn echo(port: u16) -> Result<(), Error> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    loop {
        let (mut socket, _) = listener.accept().await?;
        socket.set_nodelay(true)?;
        tokio::spawn(async move {
            let (mut r, mut w) = socket.split();
            let _ = tokio::io::copy(&mut r, &mut w).await;
        });
    }
}

struct Target {
    proxy: SocketAddr,
    name: ServerName<'static>,
    request: Vec<u8>,
    tls: TlsConnector,
    payload: Vec<u8>,
}

impl Target {
    async fn tunnel(&self) -> Result<tokio_rustls::client::TlsStream<TcpStream>, Error> {
        let tcp = TcpStream::connect(self.proxy).await?;
        tcp.set_nodelay(true)?;
        let mut tls = self.tls.connect(self.name.clone(), tcp).await?;
        tls.write_all(&self.request).await?;
        let mut head = [0u8; ESTABLISHED.len()];
        tls.read_exact(&mut head).await?;
        if head != ESTABLISHED {
            return Err(format!("refused: {}", String::from_utf8_lossy(&head)).into());
        }
        Ok(tls)
    }

    async fn round_trip(&self, tls: &mut tokio_rustls::client::TlsStream<TcpStream>, buf: &mut [u8]) -> Result<(), Error> {
        tls.write_all(&self.payload).await?;
        tls.read_exact(buf).await?;
        Ok(())
    }
}

fn histogram() -> Histogram<u64> {
    Histogram::new_with_bounds(1, 60_000_000, 3).unwrap()
}

async fn load(a: &[String]) -> Result<(), Error> {
    let fresh = match a[0].as_str() {
        "connect" => true,
        "stream" => false,
        other => return Err(format!("unknown mode {other}").into()),
    };
    let proxy: SocketAddr = a[1].parse()?;
    let upstream: u16 = a[2].parse()?;
    let dir = Path::new(&a[3]);
    let conns: usize = a[4].parse()?;
    let bytes: usize = a[5].parse()?;
    let warmup = Duration::from_secs(a[6].parse()?);
    let secs: u64 = a[7].parse()?;
    let proxy_pid = a.get(8).map(|pid| (pid.clone(), a[9].parse::<f64>().unwrap()));
    let cpu_ms = |(pid, hz): &(String, f64)| -> f64 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        // Fields after the ")" that ends the command name: utime and stime are 12th and 13th.
        let f: Vec<&str> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
        (f[11].parse::<f64>().unwrap() + f[12].parse::<f64>().unwrap()) * 1000.0 / hz
    };

    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from_pem_file(dir.join("ca.pem"))?)?;
    let chain = CertificateDer::pem_file_iter(dir.join("client.pem"))?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(dir.join("client.key"))?;
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_client_auth_cert(chain, key)?;
    // Every connect-mode operation pays a full handshake, as a fresh agent process would.
    config.resumption = rustls::client::Resumption::disabled();
    let target = Arc::new(Target {
        proxy,
        name: ServerName::try_from("localhost")?,
        request: format!("CONNECT 127.0.0.1:{upstream} HTTP/1.1\r\nHost: 127.0.0.1:{upstream}\r\n\r\n").into_bytes(),
        tls: TlsConnector::from(Arc::new(config)),
        payload: (0..bytes).map(|i| i as u8).collect(),
    });

    let measuring = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let tasks: Vec<_> = (0..conns)
        .map(|_| {
            let (target, measuring, stop) = (target.clone(), measuring.clone(), stop.clone());
            tokio::spawn(async move {
                let mut h = histogram();
                let mut errors = 0u64;
                let mut buf = vec![0u8; target.payload.len()];
                let mut kept = None;
                while !stop.load(Ordering::Relaxed) {
                    let t = Instant::now();
                    let result = async {
                        let mut tls = match kept.take() {
                            Some(tls) => tls,
                            None => target.tunnel().await?,
                        };
                        target.round_trip(&mut tls, &mut buf).await?;
                        if fresh {
                            tls.shutdown().await?;
                        } else {
                            kept = Some(tls);
                        }
                        Ok::<_, Error>(())
                    }
                    .await;
                    match result {
                        Ok(()) if measuring.load(Ordering::Relaxed) => {
                            h.saturating_record(t.elapsed().as_micros().max(1) as u64)
                        }
                        Ok(()) => {}
                        Err(e) => {
                            if measuring.load(Ordering::Relaxed) {
                                if errors == 0 {
                                    eprintln!("error: {e}");
                                }
                                errors += 1;
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    }
                }
                (h, errors)
            })
        })
        .collect();

    tokio::time::sleep(warmup).await;
    let cpu0 = proxy_pid.as_ref().map_or(0.0, cpu_ms);
    measuring.store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(secs)).await;
    measuring.store(false, Ordering::Relaxed);
    let cpu1 = proxy_pid.as_ref().map_or(0.0, cpu_ms);
    stop.store(true, Ordering::Relaxed);

    let mut all = histogram();
    let mut errors = 0;
    for t in tasks {
        let (h, e) = t.await?;
        all.add(&h)?;
        errors += e;
    }
    println!(
        "{:.1}\t{:.2}\t{:.2}\t{}\t{}\t{:.0}",
        all.len() as f64 / secs as f64,
        all.value_at_quantile(0.5) as f64 / 1000.0,
        all.value_at_quantile(0.99) as f64 / 1000.0,
        all.len(),
        errors,
        cpu1 - cpu0
    );
    Ok(())
}
