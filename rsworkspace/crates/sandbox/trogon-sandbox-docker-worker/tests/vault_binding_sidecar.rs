//! Live check of the Agent Vault runtime binding on a real Docker egress sidecar, end to end over HTTPS.
//!
//! NATS and OpenBao run as containers, the worker starts a lease with the vault binding settings, the vault binds a
//! secret into it, and a `curl` in the sandbox calls two HTTPS upstreams through the sidecar. Each upstream is a
//! container with a certificate from a throwaway test CA, which the sidecar trusts through the provider's
//! `with_upstream_ca_file`. The upstreams record only the SHA-256 of the `Authorization` header they receive, so the
//! test compares hashes inside the upstream container and never prints a value.
//!
//! The proof:
//! - the sandbox sees only the sentinel in its environment,
//! - the inject host receives the real value, which means the sandbox trusted the proxy's CA although no rule
//!   transforms traffic (a lease that only requests a vault binding gets the CA too),
//! - the other allowed host, reached the same way, receives the sentinel and never the real value.
//!
//! The hosts are domain names because the proxy decides from the TLS server name; an IP-literal target has none and
//! is relayed untouched. The sidecar resolves them through an `/etc/hosts` entry the test adds, as the default
//! bridge has no name service.
//!
//! Needs the `trogon-sandbox-egress-proxy:dev` image (override with `SANDBOX_EGRESS_PROXY_IMAGE`), built with the
//! `vault-binding` feature, and the `python:3.12-slim`, `curlimages/curl:8.11.1` and openbao images.
//!
//! ```text
//! cargo test -p trogon-sandbox-docker-worker --test vault_binding_sidecar -- --ignored --nocapture
//! ```

mod docker_support;

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use docker_support::{ALPINE_IMAGE, TestResult, fresh_id, fresh_lease_id};
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use sha2::{Digest, Sha256};
use trogon_agent_vault_domain::domain::{AttemptId, IdempotencyKey, ItemId, SessionId, VariableName};
use trogon_agent_vault_service::adapters::sandbox_binding::NatsSandboxBinding;
use trogon_agent_vault_service::plaintext::Plaintext;
use trogon_agent_vault_service::ports::{SandboxBindingProcessor, VaultSecretStore};
use trogon_agent_vault_service::secret_store::CredentialSecretStore;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{
    AllowRange, BootMode, CommandEnv, DomainPattern, DomainRule, DomainRuleAction, LeaseId, LeaseRequest,
    LeaseRequestKey, NetworkPolicy, OciImageRef, OpaqueTunnelPolicy, ProviderKind, SandboxImage, SandboxSpec,
    SandboxSpecParts, SandboxTags, StreamedOutput, TenantId, WorkspaceSource,
};
use trogon_sandbox_docker_worker::adapter::{self, DockerWorkerProvider};
use trogon_sandbox_docker_worker::digest_cache::DigestCache;
use trogon_sandbox_protocol::{Provider as _, fetch_runtime_environment};
use trogon_sandbox_providers::{ContainerHardening, DOCKER_LABEL_OWNER, OpenBaoToken, VaultBindingSidecarConfig};
use trogon_sandbox_volumes::VolumeRegion;
use trogon_secret_store::LiveOpenBao;

const UPSTREAM_IMAGE: &str = "python:3.12-slim";
const CURL_IMAGE: &str = "curlimages/curl:8.11.1";
const BOUND_HOST: &str = "bound.vault-test.example";
const OTHER_HOST: &str = "other.vault-test.example";
const DEFAULT_EGRESS_IMAGE: &str = "trogon-sandbox-egress-proxy:dev";
const UPSTREAM_PORT: u16 = 8443;
const CAPTURE_FILE: &str = "/tmp/capture";
const SESSION: &str = "vault-binding-sidecar-session";
const VARIABLE: &str = "VAULT_BOUND_KEY";
const ITEM: &str = "itm_0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d6e";
const ATTEMPT: &str = "att_0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d6f";
/// A throwaway value; it exists only in this test and the containers it starts.
const REAL: &str = "sk-live-docker-sidecar-0123456789abcdef";

fn egress_image() -> String {
    trogon_std::env::ReadEnv::var(&trogon_std::env::SystemEnv, "SANDBOX_EGRESS_PROXY_IMAGE")
        .unwrap_or_else(|_| DEFAULT_EGRESS_IMAGE.to_string())
}

fn docker(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("docker")
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Where a sidecar can reach a container whose port is published on the host at `host_address`: the container's own
/// address on the default bridge, which works on every Docker host, unlike `host.docker.internal`.
fn bridge_address(host_address: &str, container_port: u16) -> TestResult<String> {
    let host_port = host_address.rsplit(':').next().ok_or("no port in the address")?;
    let ids = docker(&["ps", "-q", "--filter", &format!("publish={host_port}")]).ok_or("docker ps")?;
    let id = ids.lines().next().ok_or("no container publishes that port")?;
    let ip = docker(&[
        "inspect",
        "--format",
        "{{.NetworkSettings.Networks.bridge.IPAddress}}",
        id,
    ])
    .ok_or("docker inspect")?;
    Ok(format!("{ip}:{container_port}"))
}

/// Certificates for the upstreams: a throwaway CA and one leaf valid for both hosts, written under a temp dir.
struct Certificates {
    dir: tempfile::TempDir,
}

impl Certificates {
    fn generate() -> TestResult<Self> {
        let ca_key = KeyPair::generate()?;
        let mut ca_params = CertificateParams::default();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.distinguished_name = {
            let mut name = DistinguishedName::new();
            name.push(DnType::CommonName, "Vault Binding Test CA");
            name
        };
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca_cert = ca_params.self_signed(&ca_key)?;
        let issuer = Issuer::new(ca_params, ca_key);

        let leaf_key = KeyPair::generate()?;
        let leaf_params = CertificateParams::new(vec![BOUND_HOST.to_string(), OTHER_HOST.to_string()])?;
        let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer)?;

        let dir = tempfile::tempdir()?;
        for (name, contents) in [
            ("ca.pem", ca_cert.pem()),
            ("leaf.pem", leaf_cert.pem()),
            ("leaf.key", leaf_key.serialize_pem()),
            ("server.py", UPSTREAM_SCRIPT.to_string()),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, contents)?;
            // The sidecar runs as an unprivileged uid and reads the CA through a bind mount.
            #[cfg(unix)]
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
        }
        #[cfg(unix)]
        std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        Ok(Self { dir })
    }

    fn ca_file(&self) -> std::path::PathBuf {
        self.dir.path().join("ca.pem")
    }
}

/// An HTTPS server that records the SHA-256 of the `Authorization` header of every request, never the header.
const UPSTREAM_SCRIPT: &str = r#"
import hashlib, http.server, ssl

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        auth = self.headers.get("Authorization", "")
        with open("/tmp/capture", "a") as out:
            out.write("auth-sha256=" + hashlib.sha256(auth.encode()).hexdigest() + "\n")
        self.send_response(200)
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"ok")

    def log_message(self, *args):
        pass

context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("/certs/leaf.pem", "/certs/leaf.key")
server = http.server.ThreadingHTTPServer(("0.0.0.0", 8443), Handler)
server.socket = context.wrap_socket(server.socket, server_side=True)
server.serve_forever()
"#;

fn header_hash(authorization: &str) -> String {
    hex::encode(Sha256::digest(authorization.as_bytes()))
}

/// An HTTPS server container, removed by name when the test ends.
struct Upstream {
    name: String,
    ip: String,
}

impl Upstream {
    async fn start(prefix: &str, certificates: &Certificates) -> TestResult<Self> {
        let name = format!("{prefix}-{}", fresh_id().to_ascii_lowercase());
        let lifeline_label = trogon_nats::test_support::process_lifeline_label().await;
        let certs = certificates.dir.path().to_str().ok_or("non-utf8 temp dir")?;
        docker(&[
            "run",
            "-d",
            "--label",
            &lifeline_label,
            "--name",
            &name,
            "-v",
            &format!("{certs}:/certs:ro"),
            UPSTREAM_IMAGE,
            "python3",
            "/certs/server.py",
        ])
        .ok_or("start the upstream")?;
        let mut upstream = Self {
            name,
            ip: String::new(),
        };
        upstream.ip = docker(&[
            "inspect",
            "--format",
            "{{.NetworkSettings.Networks.bridge.IPAddress}}",
            &upstream.name,
        ])
        .ok_or("inspect the upstream address")?;
        Ok(upstream)
    }

    /// How many requests carried exactly this `Authorization` header; the header is compared by hash, never printed.
    fn requests_with(&self, authorization: &str) -> usize {
        let line = format!("auth-sha256={}", header_hash(authorization));
        docker(&["exec", &self.name, "grep", "-c", "-F", &line, CAPTURE_FILE])
            .and_then(|count| count.parse().ok())
            .unwrap_or(0)
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", &self.name]);
    }
}

fn lease_request(bound: &Upstream, other: &Upstream) -> TestResult<LeaseRequest> {
    let rule = |host: &str| -> TestResult<DomainRule> {
        Ok(DomainRule {
            domain: DomainPattern::new(&format!("{host}:{UPSTREAM_PORT}"))?,
            action: DomainRuleAction::PassThrough,
        })
    };
    let policy = NetworkPolicy::UserDefined {
        rules: vec![rule(BOUND_HOST)?, rule(OTHER_HOST)?],
        allow_ranges: vec![
            AllowRange::new(format!("{}/32", bound.ip))?,
            AllowRange::new(format!("{}/32", other.ip))?,
        ],
        deny_ranges: vec![],
        denied_domains: vec![],
        opaque_tunnels: OpaqueTunnelPolicy::Allow,
        request_rules: vec![],
    };
    let spec = SandboxSpec::new(SandboxSpecParts {
        image: SandboxImage::Registry {
            reference: OciImageRef::parse_unqualified(CURL_IMAGE),
            pull_secret: None,
        },
        workspace: WorkspaceSource::empty(),
        env: BTreeMap::new(),
        cpu_seconds: std::num::NonZeroU32::MIN,
        memory_mib: std::num::NonZeroU32::new(256).ok_or("memory")?,
        snapshot_out: None,
        network_policy: Some(policy),
        mounts: vec![],
        drives: vec![],
        exposed_ports: vec![],
        boot_mode: BootMode::Bare,
        working_dir: None,
        user: None,
        privileged: Default::default(),
        wasi_capabilities: None,
        fs_policy: None,
        secret_bindings: Default::default(),
        vault_binding: Some(trogon_sandbox_contract::VaultBinding {
            session_id: trogon_sandbox_contract::VaultSessionId::new(SESSION)?,
            inject_hosts: trogon_sandbox_contract::InjectHosts::new(vec![DomainPattern::new(&format!(
                "{BOUND_HOST}:{UPSTREAM_PORT}"
            ))?])?,
        }),
        platform: Default::default(),
        idle_timeout_seconds: None,
        no_ttl: Default::default(),
        idle_policy: None,
        vcpu_millis: None,
        disk_mib: None,
        retention: Default::default(),
    })?;
    Ok(LeaseRequest {
        operation_id: None,
        tenant: TenantId::new("vault-binding-sidecar-test")?,
        provider_pref: vec![ProviderKind::LocalDocker],
        spec,
        ttl_seconds: 300,
        idempotency_key: LeaseRequestKey::new(fresh_id())?,
        isolation_tier: None,
        host_imports: vec![],
        required_capabilities: None,
        prewarm: Default::default(),
        tags: SandboxTags::default(),
        name: None,
        persistent: Default::default(),
        native: None,
        region: None,
        fallback_regions: Vec::new(),
    })
}

async fn sh(provider: &DockerWorkerProvider, lease: &LeaseId, script: &str) -> TestResult<(i32, String)> {
    let out = provider
        .run_command_for_lease(
            lease,
            vec!["sh".into(), "-c".into(), script.into()],
            None,
            &CommandEnv::default(),
            30,
            None,
            StreamedOutput::Disabled,
            usize::MAX,
        )
        .await?;
    Ok((out.exit_code, String::from_utf8_lossy(&out.stdout).trim().to_string()))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a Docker daemon, the vault-binding trogon-sandbox-egress-proxy:dev image, the python:3.12-slim, curlimages/curl:8.11.1 and openbao images; run with --ignored"]
async fn a_vault_binding_substitutes_the_real_value_at_the_inject_host_over_https() -> TestResult {
    let image = egress_image();
    if docker(&["image", "inspect", "--format", "{{.Id}}", &image]).is_none() {
        return Err(format!("build {image} from the trogon-sandbox-egress-proxy crate first").into());
    }
    let server = JetStreamTestServer::start().await;
    let openbao = LiveOpenBao::start().await;
    let certificates = Certificates::generate()?;
    let bound = Upstream::start("vault-bound", &certificates).await?;
    let other = Upstream::start("vault-other", &certificates).await?;

    let (secret_ref, version) = CredentialSecretStore::new(openbao.store())
        .write_new(&ItemId::parse(ITEM)?, &Plaintext::new(REAL.to_owned()))
        .await?;

    let config = VaultBindingSidecarConfig {
        nats_url: format!("nats://{}", bridge_address(server.address(), 4222)?),
        nats_creds_file: None,
        openbao_addr: format!("http://{}", bridge_address(openbao.address(), 8200)?),
        openbao_allow_plaintext: true,
        openbao_token: OpenBaoToken::new(openbao.root_token()).ok_or("empty token")?,
    };
    let owner = format!("vault-binding-sidecar-test-{}", fresh_id());
    let inner = docker_support::local_provider(egress_image())
        .await?
        .with_hardening(ContainerHardening::secure())
        .with_owner(owner.clone())
        .with_upstream_ca_file(certificates.ca_file())
        .with_vault_binding(config);
    let provider = Arc::new(DockerWorkerProvider::new(
        inner,
        ALPINE_IMAGE.to_string(),
        server.jetstream().await,
        server.address().to_string(),
        "vault-binding-sidecar-test-worker".to_string(),
        adapter::build_oci_client(vec![])?,
        "docker.io".to_string(),
        None,
        Arc::new(DigestCache::new(8)),
        VolumeRegion::new("us-east-1").ok(),
        None,
        adapter::default_warm_pool_config(),
    )?);

    let lease_id = fresh_lease_id();
    provider.lease(&lease_request(&bound, &other)?, &lease_id).await?;
    name_the_upstreams(&owner, &bound, &other)?;
    // The assertions run in their own task so that a failed assertion still reaches the cancel below, which removes
    // the sandbox and its sidecar.
    let outcome = tokio::spawn({
        let provider = Arc::clone(&provider);
        let lease_id = lease_id.clone();
        let nats = server.client().await;
        async move {
            assertions(
                &provider,
                &lease_id,
                &nats,
                &secret_ref,
                version,
                &Fixture {
                    bound,
                    other,
                    certificates,
                },
            )
            .await
            .map_err(|error| error.to_string())
        }
    })
    .await;
    let _ = provider.cancel(&lease_id).await;
    let outcome = outcome?;
    outcome.map_err(Into::into)
}

/// What the assertions compare against: the two upstreams and the certificates they serve.
struct Fixture {
    bound: Upstream,
    other: Upstream,
    certificates: Certificates,
}

async fn assertions(
    provider: &DockerWorkerProvider,
    lease: &LeaseId,
    nats: &async_nats::Client,
    secret_ref: &trogon_agent_vault_domain::domain::SecretRef,
    version: trogon_agent_vault_domain::domain::SecretVersion,
    fixture: &Fixture,
) -> TestResult {
    let Fixture {
        bound,
        other,
        certificates,
    } = fixture;
    // The sidecar starts its responders after the workload, so the vault retries until the session is answered.
    let adapter = NatsSandboxBinding::new(nats.clone()).with_timeout(Duration::from_secs(2));
    let variable = VariableName::parse(VARIABLE)?;
    let session = SessionId::parse(SESSION)?;
    let key = IdempotencyKey::for_attempt(&AttemptId::parse(ATTEMPT)?);
    let mut bound_lease = None;
    for _ in 0..20 {
        if let Ok(answered) = adapter.bind(secret_ref, version, &variable, &session, &key).await {
            bound_lease = Some(answered);
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let bound_lease = bound_lease.ok_or("the sidecar never answered the bind")?;
    assert_eq!(bound_lease.as_str(), lease.as_str(), "the bind named another lease");

    // (a) The runtime environment subject answers with a sentinel, never the real value.
    let environment = fetch_runtime_environment(nats, lease, Duration::from_secs(5))
        .await?
        .into_env();
    assert_eq!(environment.len(), 1, "expected exactly one runtime variable");
    let (name, sentinel) = &environment[0];
    assert_eq!(name, VARIABLE);
    assert_ne!(sentinel, REAL, "the runtime environment carried the real value");
    assert!(
        !sentinel.contains(REAL),
        "the runtime environment carried the real value"
    );

    // (b) A command in the sandbox sees the sentinel. Only the comparison result leaves the sandbox.
    let probe = format!("[ \"${VARIABLE}\" = '{sentinel}' ] && echo sentinel-match || echo sentinel-mismatch");
    assert_eq!(sh(provider, lease, &probe).await?, (0, "sentinel-match".to_string()));

    // (c) HTTPS requests from the sandbox through the proxy. The proxy terminates TLS for the inject host only, so
    // the sandbox trusts the proxy's CA there and that upstream receives the real value. The other allowed host is
    // relayed untouched: the sandbox sees the upstream's own certificate, so it needs the test CA (a public
    // certificate) for that call, and the upstream receives the sentinel.
    let upstream_ca = std::fs::read_to_string(certificates.ca_file())?;
    let fetch = |host: &str, trust_upstream_ca: bool| {
        let (prepare, trust) = if trust_upstream_ca {
            (
                format!("printf '%s\\n' '{upstream_ca}' > /tmp/upstream-ca.pem && "),
                "--cacert /tmp/upstream-ca.pem ",
            )
        } else {
            (String::new(), "")
        };
        format!(
            "{prepare}curl -sS --max-time 15 {trust}-o /dev/null -H \"Authorization: Bearer ${VARIABLE}\" https://{host}:{UPSTREAM_PORT}/ 2>&1"
        )
    };
    for (host, trust_upstream_ca) in [(BOUND_HOST, false), (OTHER_HOST, true)] {
        let mut reached = (1, String::new());
        for _ in 0..15 {
            reached = sh(provider, lease, &fetch(host, trust_upstream_ca)).await?;
            if reached.0 == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(
            reached.0, 0,
            "an allowed upstream must be reachable through the proxy over HTTPS: {}",
            reached.1
        );
    }
    let real_header = format!("Bearer {REAL}");
    let sentinel_header = format!("Bearer {sentinel}");
    assert!(
        bound.requests_with(&real_header) >= 1,
        "the inject host never received the real value"
    );
    assert_eq!(
        bound.requests_with(&sentinel_header),
        0,
        "the inject host received the sentinel instead of the real value"
    );
    assert!(
        other.requests_with(&sentinel_header) >= 1,
        "the other host never received the sentinel"
    );
    assert_eq!(
        other.requests_with(&real_header),
        0,
        "the real value reached a host that is not an inject host"
    );
    Ok(())
}

/// The default bridge has no name service, so the upstream names go into the workload's `/etc/hosts`, which the
/// sidecar shares because it joins the workload's network namespace. The sidecar's own root filesystem is read-only.
fn name_the_upstreams(owner: &str, bound: &Upstream, other: &Upstream) -> TestResult {
    let workloads = docker(&[
        "ps",
        "-q",
        "--filter",
        &format!("label={DOCKER_LABEL_OWNER}={owner}"),
        "--filter",
        &format!("ancestor={CURL_IMAGE}"),
    ])
    .ok_or("docker ps")?;
    let id = workloads.lines().next().ok_or("the lease started no workload")?;
    let entries = format!("{} {BOUND_HOST}\n{} {OTHER_HOST}\n", bound.ip, other.ip);
    docker(&[
        "exec",
        "-u",
        "0",
        id,
        "sh",
        "-c",
        &format!("printf '{entries}' >> /etc/hosts"),
    ])
    .ok_or("add the upstream names to the workload's /etc/hosts")?;
    Ok(())
}
