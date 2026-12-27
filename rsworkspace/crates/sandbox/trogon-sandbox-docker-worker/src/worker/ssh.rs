use super::*;

/// What the SSH stream bridge needs from the docker worker: the leases it
/// holds and its terminals.
pub(super) struct DockerSshHost {
    pub(super) provider: Arc<DockerWorkerProvider>,
    pub(super) client: Client,
    pub(super) terminals: Arc<DockerTerminals>,
    pub(super) active: ActiveLeases,
}

#[async_trait::async_trait]
impl trogon_sandbox_ssh_gateway::SshTerminalHost for DockerSshHost {
    async fn holds(&self, lease_id: &LeaseId) -> bool {
        self.active.lock().await.contains_key(lease_id)
    }

    async fn terminal(
        &self,
        req: &trogon_sandbox_contract::TerminalRequest,
    ) -> trogon_sandbox_contract::TerminalResponse {
        match serde_json::to_vec(req) {
            Ok(body) => self.terminals.handle(&self.provider, &self.client, &body).await,
            Err(e) => trogon_sandbox_contract::TerminalResponse::Failed(
                trogon_sandbox_contract::TerminalError::InvalidRequest { reason: e.to_string() },
            ),
        }
    }
}

/// Handles a broadcast SSH attach request (`sandbox.ssh.attach.>`). Routed
/// like `run_command`: every docker worker subscribes to the
/// wildcard subject, but only the worker actually holding `lease_id` acts and
/// replies.
///
/// The session is served over the stream bridge onto the lease's terminals,
/// which needs no sshd. Installing the session key for an in-container sshd
/// stays as a best effort for images that ship one.
pub(super) async fn handle_ssh_attach_msg(
    msg: async_nats::Message,
    client: Client,
    provider: Arc<DockerWorkerProvider>,
    bridge: Arc<trogon_sandbox_ssh_gateway::SshStreamBridge>,
) -> anyhow::Result<()> {
    let Some(reply) = msg.reply else {
        return Ok(());
    };

    let request: SshAttachRequest = match serde_json::from_slice(&msg.payload) {
        Ok(r) => r,
        Err(e) => {
            warn!(error = %e, "invalid ssh attach request");
            return Ok(());
        }
    };

    let Some(response) = bridge.attach(&request).await else {
        return Ok(());
    };
    if response.ok
        && let Err(e) = provider
            .ssh_attach_for_lease(&request.lease_id, request.session_id.as_str(), &request.public_key)
            .await
    {
        warn!(error = %e, "ssh session key was not installed; the stream bridge still serves the session");
    }

    let body = serde_json::to_vec(&response)?;
    client.publish(reply, Bytes::from(body)).await?;
    Ok(())
}

/// Handles a broadcast SSH detach request (`sandbox.ssh.detach.>`). Routed
/// like [`handle_ssh_attach_msg`].
pub(super) async fn handle_ssh_detach_msg(
    msg: async_nats::Message,
    client: Client,
    provider: Arc<DockerWorkerProvider>,
    bridge: Arc<trogon_sandbox_ssh_gateway::SshStreamBridge>,
) -> anyhow::Result<()> {
    let Some(reply) = msg.reply else {
        return Ok(());
    };

    let request: SshDetachRequest = match serde_json::from_slice(&msg.payload) {
        Ok(r) => r,
        Err(e) => {
            warn!(error = %e, "invalid ssh detach request");
            return Ok(());
        }
    };

    let Some(response) = bridge.detach(&request).await else {
        return Ok(());
    };
    if response.ok
        && let Err(e) = provider
            .ssh_detach_for_lease(&request.lease_id, request.session_id.as_str())
            .await
    {
        warn!(error = %e, "ssh session key was not removed");
    }

    let body = serde_json::to_vec(&response)?;
    client.publish(reply, Bytes::from(body)).await?;
    Ok(())
}
