use std::{collections::BTreeMap, num::NonZeroU32};

use anyhow::{Context, Result, ensure};
use trogon_sandbox_contract::{
    LeasePersistence, LeaseRequest, LeaseRequestKey, OciImageRef, ProviderKind, SandboxImage, SandboxSpec,
    SandboxSpecParts, TenantId, WorkspaceSource,
};

use crate::{
    report::{Provider, ReportView, constants::OUTPUT_LIMIT, digest},
    wire::ReportSpec,
};

use super::Run;

impl Provider {
    pub(crate) fn live_digest(self, image: &str) -> String {
        digest(format!("report.v1/{}/{image}", self.name()).as_bytes())
    }

    pub(crate) fn live_output(self, input: &str) -> Vec<u8> {
        match self {
            Self::WasmCloud => format!("hello from guest\nGUEST_VAR={input}\n").into_bytes(),
            Self::Kubernetes => format!("{input}\n").into_bytes(),
        }
    }

    pub(crate) fn live_spec(self, image: &str, deadline: u64) -> Result<ReportSpec> {
        ensure!(
            image.len() == 64 && image.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid image digest"
        );
        Ok(ReportSpec {
            provider: self.name().into(),
            profile: self.live_policy().into(),
            deadline,
            image_digest: image.into(),
            input_digest: self.live_digest(image),
            format: "utf8".into(),
            cpu_millis: 0,
            memory_bytes: 128 << 20,
            output_limit: OUTPUT_LIMIT,
            command_digest: match self {
                Self::Kubernetes => digest(&serde_json::to_vec(&self.command(image))?),
                Self::WasmCloud => String::new(),
            },
        })
    }

    pub(super) fn command(self, image: &str) -> Vec<String> {
        vec!["/bin/echo".into(), self.live_digest(image)]
    }

    pub(super) fn kind(self) -> ProviderKind {
        match self {
            Self::Kubernetes => ProviderKind::K8sMicroVm,
            Self::WasmCloud => ProviderKind::Wasmcloud,
        }
    }
}

impl Run<'_> {
    pub(super) fn lease_request(&self, view: &ReportView) -> Result<LeaseRequest> {
        let provider = self.request.provider;
        let spec = view.spec()?;
        let mut env = BTreeMap::new();
        let repository = match provider {
            Provider::Kubernetes => "report",
            Provider::WasmCloud => {
                env.insert("GUEST_VAR".into(), view.input_digest.clone());
                "hello-guest"
            }
        };
        let reference = OciImageRef::parse_unqualified(&format!(
            "127.0.0.1:{}/trogon-sandbox/{repository}@sha256:{}",
            self.request.registry_port, spec.image_digest
        ));
        ensure!(reference.digest.is_some(), "expected immutable image");
        let request = SandboxSpec::new(SandboxSpecParts {
            image: SandboxImage::Registry {
                reference,
                pull_secret: None,
            },
            workspace: WorkspaceSource::empty(),
            env,
            cpu_seconds: NonZeroU32::new(30).context("cpu budget")?,
            memory_mib: NonZeroU32::new((spec.memory_bytes >> 20).try_into()?).context("memory budget")?,
            snapshot_out: None,
            network_policy: None,
            mounts: Vec::new(),
            drives: Vec::new(),
            exposed_ports: Vec::new(),
            boot_mode: Default::default(),
            working_dir: None,
            user: None,
            privileged: Default::default(),
            wasi_capabilities: None,
            fs_policy: None,
            secret_bindings: Default::default(),
            platform: Default::default(),
            idle_timeout_seconds: None,
            no_ttl: Default::default(),
            idle_policy: None,
            vcpu_millis: None,
            disk_mib: None,
            retention: Default::default(),
            vault_binding: None,
        })?;
        Ok(LeaseRequest {
            tenant: TenantId::new(self.store.application.clone())?,
            provider_pref: vec![provider.kind()],
            spec: request,
            ttl_seconds: 180,
            idempotency_key: LeaseRequestKey::new(view.operation_id.clone())?,
            isolation_tier: None,
            host_imports: Vec::new(),
            required_capabilities: None,
            prewarm: Default::default(),
            tags: Default::default(),
            name: None,
            persistent: LeasePersistence::Ephemeral,
            native: None,
            region: None,
            fallback_regions: Vec::new(),
            operation_id: None,
        })
    }
}
