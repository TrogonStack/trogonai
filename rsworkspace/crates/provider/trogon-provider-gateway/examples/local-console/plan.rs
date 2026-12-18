//! One backend runtime per durable ChatGPT connection. The slot lock serializes
//! activation, service calls, revocation and changes to the browser binding.
use super::*;
use host::conflict;

#[derive(Default)]
pub struct Plan {
    runtime: Slot,
    ledger: Option<(String, ledger::Ledger)>,
}

impl Plan {
    pub fn enrolled(&mut self, connection: Connection) {
        self.ledger = None;
        self.runtime = Slot {
            active: Some(Box::new(connection)),
            ..Default::default()
        };
    }

    pub async fn suspend(&mut self) {
        if let Some(connection) = self.runtime.active.take() {
            Box::pin(connection.shutdown()).await;
        }
    }

    // Both monotonic and absolute deadlines must leave enough time for a
    // streaming request. An executor can be replaced without rotating OAuth.
    async fn ensure(&mut self, host: &Host, link: Link, mut saved: Saved) -> Result<(), Code> {
        if let Some(connection) = &self.runtime.active {
            if connection.id != saved.id
                || !connection
                    .link
                    .as_ref()
                    .is_some_and(|current| current.revision == link.revision)
            {
                return Err(constants::DOWN);
            }
            if connection.until > Instant::now() + Duration::from_secs(90)
                && connection.service.active().await.map_err(|_| constants::DOWN)?
            {
                return Ok(());
            }
            self.suspend().await;
        }
        let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
        let registration = saved.registration(host).await.map_err(|_| constants::DOWN)?;
        let until = now().map_err(|_| constants::DOWN)? + constants::PLAN_LEASE;
        let deadline = UNIX_EPOCH + Duration::from_secs(until.try_into().map_err(|_| constants::DOWN)?);
        let auth = DurableAuth::UseChatGpt(registration, deadline);
        let mut c = Box::pin(activate(host, storage, &mut saved, auth, true, until))
            .await
            .map_err(|_| constants::DOWN)?;
        c.link = Some(link);
        self.runtime.active = Some(Box::new(c));
        Ok(())
    }

    pub async fn status(
        &self,
        host: &Host,
        storage: &Storage,
        index: usize,
        binding: Binding,
        view: &mut Slot,
        pending: bool,
    ) -> Reply {
        if let Some((link, saved)) = read(storage, index).await.map_err(|_| constants::DOWN)? {
            if saved.until <= now().map_err(|_| constants::DOWN)? {
                let request = owner::Request::issue(&mut view.approval, link.revision);
                return Ok(Json(wire::State {
                    state: "locked",
                    request_id: Some(request),
                    ..Default::default()
                })
                .into_response());
            }
            if saved.browser == binding {
                view.approval = None;
                saved.registration(host).await.map_err(|_| constants::DOWN)?;
                if saved
                    .legacy_revision(host, storage)
                    .await
                    .map_err(|_| constants::DOWN)?
                    .is_some()
                {
                    return Ok(Json(wire::State {
                        state: "active",
                        connection_id: Some(&saved.id),
                        requires_reconnection: Some(true),
                        ..Default::default()
                    })
                    .into_response());
                }
                return Ok(Json(wire::State {
                    state: "active",
                    connection_id: Some(&saved.id),
                    ..Default::default()
                })
                .into_response());
            }
        }
        view.status(host, index, true, pending).await
    }

    pub async fn approve_browser(
        &mut self,
        host: &Host,
        index: usize,
        revision: u64,
        browser: Binding,
        expires: Instant,
    ) -> Result<(), ()> {
        let storage = host.storage.as_ref().ok_or(())?;
        let (mut link, mut saved) = read(storage, index).await?.ok_or(())?;
        if link.revision != revision
            || saved.until > now()?
            || saved.browser == browser
            || host.sessions.lock().await.contains_key(&saved.browser)
        {
            return Err(());
        }
        saved.registration(host).await?;
        saved.browser = browser;
        saved.session_until = now()? + expires.saturating_duration_since(Instant::now()).as_secs() as i64;
        saved.until = saved.session_until;
        remaining(saved.until)?;
        link.replace(&saved).await?;
        if let Some(c) = &mut self.runtime.active {
            c.link = Some(link);
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn expire_executor(&mut self) -> Result<(), Code> {
        self.runtime.active.as_mut().ok_or(Code::CONFLICT)?.until = Instant::now();
        Ok(())
    }

    #[cfg(test)]
    pub async fn expire_browser(&mut self, storage: &Storage, index: usize) -> Result<Binding, ()> {
        let (mut link, saved) = read(storage, index).await?.ok_or(())?;
        link.expire_browser(storage).await?;
        if let Some(c) = &mut self.runtime.active {
            c.link = Some(link);
        }
        Ok(saved.browser)
    }

    pub async fn browser_call(&mut self, host: &Host, index: usize, binding: Binding, op: &str, form: &Form) -> Reply {
        let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
        let Some((link, saved)) = read(storage, index).await.map_err(|_| constants::DOWN)? else {
            return Ok(conflict("reconnect"));
        };
        let authorized = saved.browser == binding
            && saved.until > now().map_err(|_| constants::DOWN)?
            && form.get("connectionId") == Some(saved.id.as_str());
        trogon_provider_gateway::llm::telemetry::Stage::Authorize
            .start()
            .complete(authorized);
        if !authorized {
            return Ok(conflict("reconnect"));
        }
        saved.registration(host).await.map_err(|_| constants::DOWN)?;
        let legacy = saved
            .legacy_revision(host, storage)
            .await
            .map_err(|_| constants::DOWN)?
            .is_some();
        match op {
            "ledger" => {
                form.only(&["slot", "connectionId", "cursor"])?;
                if !self.ledger.as_ref().is_some_and(|(id, _)| id == &saved.id) {
                    let (gateway, inputs) = storage.clients(index).await.map_err(|_| constants::DOWN)?;
                    self.ledger = Some((
                        saved.id.clone(),
                        ledger::Ledger::new(gateway, jetstream::new(inputs.broker), saved.ledger_start),
                    ));
                }
                let (_, ledger) = self.ledger.as_ref().ok_or(constants::DOWN)?;
                return tokio::time::timeout(
                    Duration::from_secs(10),
                    Box::pin(async {
                        if legacy {
                            ledger.legacy(&saved.id, form.get("cursor")).await
                        } else {
                            ledger.read(&saved.id, form.get("cursor")).await
                        }
                    }),
                )
                .await
                .map_err(|_| constants::DOWN)?;
            }
            "models" | "disconnect" => form.only(&["slot", "connectionId"])?,
            "test" => form.only(&["slot", "connectionId", "model", "prompt"])?,
            _ => return Err(constants::BAD),
        }
        if legacy {
            if op != "disconnect" {
                return Ok(conflict("reconnect"));
            }
            Box::pin(saved.remove_legacy(host, storage, link))
                .await
                .map_err(|_| constants::DOWN)?;
            self.ledger = None;
            return Ok(Code::NO_CONTENT.into_response());
        }
        let deadline = saved.until;
        self.ensure(host, link, saved).await?;
        if deadline <= now().map_err(|_| constants::DOWN)? {
            return Ok(conflict("reconnect"));
        }
        Box::pin(self.runtime.operate(op, form, true)).await
    }

    pub async fn service_call(
        &mut self,
        host: &Host,
        index: usize,
        caller: &identity::Caller,
        id: &str,
        request: service::Operation,
    ) -> Reply {
        let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
        let (link, saved) = read(storage, index)
            .await
            .map_err(|_| constants::DOWN)?
            .ok_or(Code::FORBIDDEN)?;
        if saved.id != id {
            return Err(Code::FORBIDDEN);
        }
        caller.require_live()?;
        saved.registration(host).await.map_err(|_| constants::DOWN)?;
        let permission = storage
            .permissions
            .authorize(host, caller, index, id, &saved.deployment, &request);
        if let Err(code) = trogon_provider_gateway::llm::telemetry::Stage::Authorize
            .start()
            .check(permission)
            .await
        {
            let _ = storage.audit.decision(Some(caller), request.name(), None).await;
            return Err(code);
        }
        // A duplicate must not start a new executor, even after a cold restart.
        if let service::Operation::Responses { key, .. } = &request {
            service::claim(storage, caller, id, *key).await?;
        }
        self.ensure(host, link, saved).await?;
        caller.require_live()?;
        let c = self.runtime.active.as_ref().ok_or(constants::DOWN)?;
        let inference = matches!(request, service::Operation::Responses { .. });
        let result = match request {
            service::Operation::Models => c.service.models().await,
            service::Operation::Responses { model, body, key } => {
                Box::pin(c.service.native_responses(&model, body, key)).await
            }
        };
        self.runtime.forward(result, inference).await
    }

    pub async fn pin(&self, host: &Host, index: usize) -> Result<(String, Binding), Code> {
        let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
        let (_, saved) = read(storage, index)
            .await
            .map_err(|_| constants::DOWN)?
            .ok_or(Code::CONFLICT)?;
        saved.registration(host).await.map_err(|_| constants::DOWN)?;
        Ok((saved.id, saved.deployment))
    }
}
