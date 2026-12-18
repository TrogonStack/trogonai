//! The local index stores hashed browser bindings, account metadata and event positions.
//! Credentials and rotations remain in the broker's protected custody stores.
use super::*;
use auth::Authorization;
use managed_broker::DurableAuth;
use std::time::{SystemTime, UNIX_EPOCH};
use storage::Storage;

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    browser: Binding,
    deployment: Binding,
    id: String,
    slot: usize,
    session_until: i64,
    // Legacy index field. For ChatGPT this bounds browser access only.
    until: i64,
    #[serde(default, deserialize_with = "positions")]
    ledger_start: ledger::Positions,
}

// The first eight sources keep their original offsets across the rollout.
fn positions<'de, D: serde::Deserializer<'de>>(d: D) -> Result<ledger::Positions, D::Error> {
    let mut positions = Vec::<u64>::deserialize(d)?;
    if matches!(positions.len(), 8..=10) {
        positions.resize(ledger::Positions::default().len(), 0);
    }
    positions
        .try_into()
        .map_err(|_| serde::de::Error::custom("invalid ledger positions"))
}

pub struct Link {
    store: jetstream::kv::Store,
    key: String,
    revision: u64,
    slot: usize,
    browser_until: i64,
}

impl Link {
    pub fn is_plan(&self) -> bool {
        self.slot < 2
    }

    pub fn browser_expired(&self) -> bool {
        !now().is_ok_and(|current| self.browser_until > current)
    }

    async fn replace(&mut self, saved: &Saved) -> Result<(), ()> {
        let bytes = serde_json::to_vec(saved).map_err(|_| ())?;
        self.revision = self
            .store
            .update(&self.key, bytes.into(), self.revision)
            .await
            .map_err(|_| ())?;
        self.browser_until = saved.session_until;
        Ok(())
    }

    #[cfg(test)]
    pub async fn expire_browser(&mut self, storage: &Storage) -> Result<(), ()> {
        let (current, mut saved) = read(storage, self.slot).await?.ok_or(())?;
        if !self.is_plan() || self.revision != current.revision {
            return Err(());
        }
        saved.until = now()?;
        saved.session_until = saved.until;
        self.replace(&saved).await
    }

    pub async fn clear(self) -> Result<(), ()> {
        self.store
            .delete_expect_revision(self.key, Some(self.revision))
            .await
            .map_err(|_| ())
    }
}

fn now() -> Result<i64, ()> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ())?
        .as_secs()
        .try_into()
        .map_err(|_| ())
}

fn scope(host: &Host, slot: usize, registration: Option<&Registration>) -> Result<Binding, ()> {
    let i = &host.installation;
    let bytes = serde_json::to_vec(&(
        &host.origin,
        &i.organization,
        &i.environment,
        &i.host_id,
        host.tenant.as_str(),
        host.person.principal_id().as_str(),
        slot,
        registration,
    ))
    .map_err(|_| ())?;
    Ok(Sha256::digest(bytes).into())
}

fn slot_number(index: usize, plan: bool) -> usize {
    if plan { index } else { index + 2 }
}

async fn read(storage: &Storage, slot: usize) -> Result<Option<(Link, Saved)>, ()> {
    let key = format!("account.{slot}");
    let Some(entry) = storage.links.entry(&key).await.map_err(|_| ())? else {
        return Ok(None);
    };
    if entry.operation != jetstream::kv::Operation::Put {
        return Ok(None);
    }
    let saved: Saved = serde_json::from_slice(&entry.value).map_err(|_| ())?;
    let link = Link {
        store: storage.links.clone(),
        key,
        revision: entry.revision,
        slot,
        browser_until: saved.session_until,
    };
    if saved.slot != slot
        || saved.until > saved.session_until
        || URL_SAFE_NO_PAD.decode(&saved.id).map_err(|_| ())?.len() != 32
    {
        return Err(());
    }
    Ok(Some((link, saved)))
}

pub async fn slot_for(storage: &Storage, id: &str) -> Result<usize, Code> {
    let mut found = None;
    for index in 0..2 {
        if read(storage, index)
            .await
            .map_err(|_| constants::DOWN)?
            .is_some_and(|(_, saved)| saved.id == id)
            && found.replace(index).is_some()
        {
            return Err(Code::FORBIDDEN);
        }
    }
    found.ok_or(Code::FORBIDDEN)
}

pub async fn occupied(storage: &Storage, index: usize, plan: bool) -> Result<bool, ()> {
    Ok(read(storage, slot_number(index, plan)).await?.is_some())
}

pub async fn restore_browser(
    host: &Host,
    storage: &Storage,
    slot: usize,
) -> Result<Option<(Binding, Instant, Option<Connection>)>, ()> {
    let Some((link, mut saved)) = read(storage, slot).await? else {
        return Ok(None);
    };
    if saved.until <= now()? {
        if !link.is_plan() {
            link.clear().await?;
        }
        return Ok(None);
    }
    if link.is_plan() {
        // A browser may resume its view. Only a model operation starts the executor.
        saved.registration(host).await?;
        return Ok(Some((saved.browser, remaining(saved.until)?, None)));
    }
    if scope(host, slot, None)? != saved.deployment {
        return Err(());
    }
    let expires = remaining(saved.session_until)?;
    if saved.legacy_revision(host, storage).await?.is_some() {
        return Ok(Some((saved.browser, expires, None)));
    }
    let until = saved.until;
    let mut connection = Box::pin(activate(
        host,
        storage,
        &mut saved,
        DurableAuth::OpenRouter(None),
        true,
        until,
    ))
    .await?;
    connection.link = Some(link);
    Ok(Some((saved.browser, expires, Some(connection))))
}

impl Saved {
    fn provider(&self) -> Provider {
        if self.slot < 2 {
            Provider::ChatGpt
        } else {
            Provider::OpenRouter
        }
    }

    async fn legacy_revision(&self, host: &Host, storage: &Storage) -> Result<Option<u64>, ()> {
        local_gateway_tests::legacy(
            &storage.gateway(self.slot).await?,
            &self.id,
            &host.person,
            self.provider(),
        )
        .await
    }

    async fn gateway(&self, host: &Host, storage: &Storage) -> Result<Arc<identity::Gateway>, ()> {
        let registration = if self.slot < 2 {
            let installation = host.installation(self.slot).await?;
            let account = host.account(self.slot, &installation)?;
            let expected = installation.registration.ok_or(())?;
            if scope(host, self.slot, Some(&expected))? != self.deployment
                || account.registration().await.map_err(|_| ())?.as_ref() != Some(&expected)
            {
                return Err(());
            }
            Some((account, expected))
        } else {
            if scope(host, self.slot, None)? != self.deployment {
                return Err(());
            }
            None
        };
        Ok(Arc::new(identity::Gateway {
            identities: storage.identities.clone(),
            owner: host.person.clone(),
            app: identity::app_id(&self.deployment),
            registration,
        }))
    }

    async fn remove_legacy(&self, host: &Host, storage: &Storage, link: Link) -> Result<(), ()> {
        let _guard = storage.boot.lock().await;
        let (current, saved) = read(storage, self.slot).await?.ok_or(())?;
        if current.revision != link.revision || saved.id != self.id || self.until <= now()? {
            return Err(());
        }
        let gateway = self.gateway(host, storage).await?;
        let (js, inputs) = storage.clients(self.slot).await?;
        Box::pin(local_gateway_tests::disconnect_legacy(
            &js,
            &host.tenant,
            host.person.clone(),
            &self.id,
            self.provider(),
            gateway.clone(),
        ))
        .await?;
        let registration = gateway.registration.as_ref().map(|(_, registered)| registered);
        managed_broker::remove_credential(inputs, host.tenant.as_str(), &self.id, registration).await?;
        link.clear().await
    }

    async fn registration(&self, host: &Host) -> Result<Registration, ()> {
        let registration = host.installation(self.slot).await?.registration.ok_or(())?;
        if scope(host, self.slot, Some(&registration))? != self.deployment {
            return Err(());
        }
        Ok(registration)
    }
}

#[path = "plan.rs"]
mod plan;
pub use plan::Plan;

// OpenRouter has no unattended service access. An older link may only be
// viewed and removed by the browser already associated with it.
pub async fn legacy_router(
    host: &Host,
    storage: &Storage,
    index: usize,
    browser: Binding,
    op: &str,
    form: &Form,
    view: &mut Slot,
) -> Result<Option<Response>, Code> {
    let slot = slot_number(index, false);
    let Some((link, saved)) = read(storage, slot).await.map_err(|_| constants::DOWN)? else {
        return Ok(None);
    };
    if saved.browser != browser || scope(host, slot, None).map_err(|_| constants::DOWN)? != saved.deployment {
        return Ok(None);
    }
    let Some(revision) = saved
        .legacy_revision(host, storage)
        .await
        .map_err(|_| constants::DOWN)?
    else {
        return Ok(None);
    };
    if saved.until <= now().map_err(|_| constants::DOWN)? {
        return Ok(Some(host::conflict("reconnect")));
    }
    if op == "status" {
        form.only(&["slot"])?;
        let mut state = serde_json::to_value(wire::State {
            state: "reconnect",
            connection_id: Some(&saved.id),
            revision: Some(revision.to_string()),
            ..Default::default()
        })
        .map_err(|_| constants::DOWN)?;
        Slot::router_metadata(&mut state, index);
        return Ok(Some(Json(state).into_response()));
    }
    if op == "ledger" && form.get("connectionId") == Some(saved.id.as_str()) {
        form.only(&["slot", "connectionId", "cursor"])?;
        if !view.legacy_ledger.as_ref().is_some_and(|(id, _)| id == &saved.id) {
            let (gateway, inputs) = storage.clients(slot).await.map_err(|_| constants::DOWN)?;
            view.legacy_ledger = Some((
                saved.id.clone(),
                ledger::Ledger::new(gateway, jetstream::new(inputs.broker), saved.ledger_start),
            ));
        }
        let (_, ledger) = view.legacy_ledger.as_ref().ok_or(constants::DOWN)?;
        return tokio::time::timeout(
            Duration::from_secs(10),
            Box::pin(ledger.legacy(&saved.id, form.get("cursor"))),
        )
        .await
        .map_err(|_| constants::DOWN)?
        .map(Some);
    }
    if op != "disconnect"
        || form.get("connectionId") != Some(saved.id.as_str())
        || form.get("revision") != Some(revision.to_string().as_str())
    {
        return Ok(Some(host::conflict("reconnect")));
    }
    form.only(&["slot", "connectionId", "revision"])?;
    Box::pin(saved.remove_legacy(host, storage, link))
        .await
        .map_err(|_| constants::DOWN)?;
    view.legacy_ledger = None;
    Ok(Some(Code::NO_CONTENT.into_response()))
}

fn remaining(deadline: i64) -> Result<Instant, ()> {
    let seconds = deadline - now()?;
    if !(1..=28800).contains(&seconds) {
        return Err(());
    }
    Ok(Instant::now() + Duration::from_secs(seconds as u64))
}

pub async fn create(
    host: &Host,
    storage: &Storage,
    auth: Authorization,
    browser: Binding,
    index: usize,
    expires: Instant,
) -> Result<Connection, ()> {
    let _guard = storage.boot.lock().await;
    let plan = matches!(&auth, Authorization::Plan(_));
    let slot = slot_number(index, plan);
    if read(storage, slot).await?.is_some() {
        return Err(());
    }
    let (authority, deployment) = match auth {
        Authorization::Plan(grant) => {
            let deployment = scope(host, slot, Some(&grant.registration))?;
            (
                DurableAuth::ChatGpt(grant.registration.clone(), Some(grant)),
                deployment,
            )
        }
        Authorization::Router(key) => (DurableAuth::OpenRouter(Some(key)), scope(host, slot, None)?),
    };
    let start = now()?;
    let session_until = start + expires.saturating_duration_since(Instant::now()).as_secs() as i64;
    let until = session_until.min(start + if plan { 28800 } else { 3600 });
    let mut saved = Saved {
        browser,
        deployment,
        id: random(),
        slot,
        until,
        session_until,
        ledger_start: ledger::Positions::default(),
    };
    let executor_until = if plan { start + constants::PLAN_LEASE } else { until };
    let mut c = Box::pin(activate(host, storage, &mut saved, authority, false, executor_until)).await?;
    let bytes = serde_json::to_vec(&saved).map_err(|_| ())?;
    let key = format!("account.{slot}");
    let Ok(revision) = storage.links.create(&key, bytes.into()).await else {
        Box::pin(c.stop()).await;
        return Err(());
    };
    c.link = Some(Link {
        store: storage.links.clone(),
        key,
        revision,
        slot,
        browser_until: saved.session_until,
    });
    Ok(c)
}

async fn activate(
    host: &Host,
    storage: &Storage,
    saved: &mut Saved,
    auth: DurableAuth,
    resume: bool,
    executor_until: i64,
) -> Result<Connection, ()> {
    let until = remaining(executor_until)?;
    let (js, inputs) = storage.clients(saved.slot).await?;
    let mut ledger = ledger::Ledger::new(js.clone(), jetstream::new(inputs.broker.clone()), saved.ledger_start);
    if !resume {
        // The boot lock covers both the boundary read and the first writes.
        saved.ledger_start = ledger.begin().await?;
    }
    let restore = inputs.restore.clone();
    let suffix = uuid::Uuid::new_v4().to_string();
    let kind = saved.provider();
    let gateway = saved.gateway(host, storage).await?;
    let broker = Box::pin(NativeBrokerFixture::durable(
        inputs,
        host.tenant.as_str(),
        &saved.id,
        host.provider.clone(),
        auth,
        &suffix,
    ))
    .await
    .map_err(|_| eprintln!("Cannot reopen local broker history or authorize its executor."))?;
    let Ok(service) = Box::pin(Managed::durable(
        js,
        &host.tenant,
        host.person.clone(),
        &saved.id,
        &broker,
        kind,
        host.simulated,
        &suffix,
        resume,
        executor_until,
        restore,
        gateway,
    ))
    .await
    else {
        eprintln!("Cannot authorize relay against the stored provider connection.");
        if resume {
            broker.suspend().await;
        } else {
            broker.stop().await;
        }
        return Err(());
    };
    let c = Connection {
        id: saved.id.clone(),
        ledger,
        service,
        broker,
        link: None,
        until,
        _bus: None,
    };
    if !resume && (c.service.active().await != Ok(true) || kind == Provider::OpenRouter && c.verify().await != Ok(true))
    {
        Box::pin(c.stop()).await;
        return Err(());
    }
    Ok(c)
}

#[test]
fn existing_links_open_without_ledger_boundaries_and_new_links_preserve_each_position() {
    let old = json!({
        "browser": vec![1u8; 32], "deployment": vec![2u8; 32],
        "id": random(), "slot": 0, "until": 1, "session_until": 2
    });
    let mut saved: Saved = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(saved.ledger_start, ledger::Positions::default());
    let mut previous = old;
    let all = [3, 81, 79, 21, 4, 9, 90, 44, 11, 12, 13];
    for length in 8..all.len() {
        previous["ledger_start"] = json!(&all[..length]);
        let loaded: Saved = serde_json::from_value(previous.clone()).unwrap();
        assert_eq!(loaded.ledger_start[..length], all[..length]);
        assert!(loaded.ledger_start[length..].iter().all(|position| *position == 0));
    }
    for invalid in [vec![0; 7], vec![0; 12]] {
        previous["ledger_start"] = json!(invalid);
        assert!(serde_json::from_value::<Saved>(previous.clone()).is_err());
    }
    saved.ledger_start = all;
    let loaded: Saved = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
    assert_eq!(loaded.ledger_start, saved.ledger_start);
}

#[test]
fn restart_never_extends_or_revives_a_browser_binding() {
    let current = now().unwrap();
    assert!(remaining(current - 1).is_err());
    assert!(remaining(current).is_err());
    assert!(remaining(current + 86400).is_err());
    let deadline = remaining(current + 60).unwrap();
    assert!(deadline > Instant::now());
    assert!(deadline <= Instant::now() + Duration::from_secs(60));
}
