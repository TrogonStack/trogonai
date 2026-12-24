//! Private local control routes for the demo service and test-only inspection.
use super::*;
pub use request::slot;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

pub async fn listen() -> std::io::Result<(UnixListener, PathBuf)> {
    let dir = Path::new("/tmp/trogonai-owner");
    if let Err(err) = std::fs::DirBuilder::new().mode(0o700).create(dir)
        && err.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(err);
    }
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir()
        || meta.uid() != std::fs::metadata("/proc/self")?.uid()
        || meta.permissions().mode() & 0o777 != 0o700
    {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    super::bind_socket(dir.join("control.sock")).await
}

pub fn router(host: &Arc<Host>) -> Router {
    let app = Router::new().route("/service", post(service::configure));
    #[cfg(test)]
    let app = app
        .route("/verify-audit", post(verify_audit))
        .route("/expire", post(expire))
        .route("/expire-executor", post(expire_executor));
    app.layer(DefaultBodyLimit::max(1024)).with_state(host.clone())
}

#[cfg(test)]
async fn verify_audit(State(host): State<Arc<Host>>) -> Result<Code, Code> {
    use buffa::Message as _;
    use trogonai_proto::platform::audit::v1::{AuditDecision, AuditRecord, audit_actor::Kind, audit_record::Detail};
    if !host.simulated {
        return Err(Code::FORBIDDEN);
    }
    let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
    let stream = storage.audit_stream().await.map_err(|_| constants::DOWN)?;
    let mut anonymous = false;
    let mut allowed = false;
    let mut denied = false;
    let total = stream.cached_info().state.last_sequence;
    if !(1..=128).contains(&total) {
        return Err(constants::DOWN);
    }
    for sequence in 1..=total {
        let message = stream.get_raw_message(sequence).await.map_err(|_| constants::DOWN)?;
        let record = AuditRecord::decode_from_slice(&message.payload).map_err(|_| constants::DOWN)?;
        if matches!(record.detail, Some(Detail::WriterLifecycle(_))) {
            continue;
        }
        if record.tenant.value != host.tenant.as_str()
            || record.project.value != "project"
            || !matches!(record.detail, Some(Detail::GatewayDecision(_)))
        {
            return Err(constants::DOWN);
        }
        let attribution = record.attribution;
        match (record.actor.kind.as_ref(), attribution.decision.as_known()) {
            (Some(Kind::Unattributed(_)), Some(AuditDecision::AUDIT_DECISION_DENY)) => anonymous = true,
            (Some(Kind::Agent(agent)), Some(AuditDecision::AUDIT_DECISION_DENY)) => {
                denied |= agent.agent_id.value == "worker-b";
            }
            (Some(Kind::Agent(agent)), Some(AuditDecision::AUDIT_DECISION_ALLOW)) => {
                if agent.agent_id.value != "worker-a"
                    || attribution.policy_source.as_deref() != Some("AGENT_CONNECTION_PERMISSIONS")
                    || attribution.projection_revision.is_none_or(|n| n == 0)
                    || attribution.rule_ids.len() != 1
                {
                    return Err(constants::DOWN);
                }
                allowed = true;
            }
            _ => return Err(constants::DOWN),
        }
    }
    (anonymous && allowed && denied)
        .then_some(Code::NO_CONTENT)
        .ok_or(constants::DOWN)
}

#[cfg(test)]
async fn expire_executor(State(host): State<Arc<Host>>, body: axum::body::Bytes) -> Result<Code, Code> {
    if !host.simulated {
        return Err(Code::FORBIDDEN);
    }
    let form = Form::parse(&body)?;
    form.only(&["slot"])?;
    host.plans[slot(&form)?].lock().await.expire_executor()?;
    Ok(Code::NO_CONTENT)
}

#[cfg(test)]
async fn expire(State(host): State<Arc<Host>>, body: axum::body::Bytes) -> Result<Code, Code> {
    if !host.simulated {
        return Err(Code::FORBIDDEN);
    }
    let form = Form::parse(&body)?;
    form.only(&["slot"])?;
    let index = slot(&form)?;
    let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
    let binding = host.plans[index]
        .lock()
        .await
        .expire_browser(storage, index)
        .await
        .map_err(|_| Code::CONFLICT)?;
    let session = host
        .sessions
        .lock()
        .await
        .get(&binding)
        .cloned()
        .ok_or(Code::CONFLICT)?;
    session.lock().await.expires = Instant::now();
    host.reap(false).await;
    Ok(Code::NO_CONTENT)
}
