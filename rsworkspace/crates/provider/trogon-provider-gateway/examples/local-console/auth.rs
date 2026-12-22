use super::*;
use request::conflict;

// Compose keeps the connection in durable custody; isolated fixtures hold it in memory.
async fn connect(
    host: &Host,
    auth: Authorization,
    binding: Binding,
    index: usize,
    expires: Instant,
) -> Result<Connection, ()> {
    match &host.storage {
        Some(storage) => Box::pin(durable::create(host, storage, auth, binding, index, expires)).await,
        None => Box::pin(Connection::start(host, auth)).await,
    }
}

pub(super) async fn begin(
    host: &Host,
    session: &mut Session,
    binding: Binding,
    form: &Form,
    index: usize,
    plan: bool,
) -> Reply {
    if session.pending.is_some() || session.slots[index].active.is_some() {
        return Ok(conflict("busy"));
    }
    if let Some(storage) = &host.storage
        && durable::occupied(storage, index, plan)
            .await
            .map_err(|_| constants::DOWN)?
    {
        durable::clear_expired(host, storage, index, plan).await?;
        if durable::occupied(storage, index, plan)
            .await
            .map_err(|_| constants::DOWN)?
        {
            return Ok(conflict("busy"));
        }
        session.slots[index].removal_ledger = None;
    }
    let (flow, location, seconds) = if plan {
        form.only(&["slot", "intent", "deployment"])?;
        if !host.matches_deployment(form) {
            return Ok(conflict("reconnect"));
        }
        let Ok(lease) = host.attempts[index].clone().try_lock_owned() else {
            return Ok(conflict("busy"));
        };
        let (expected, account) = host.enrollment(index).await.map_err(|_| constants::DOWN)?;
        let intent = match (form.get("intent"), expected.registration.is_some()) {
            (Some("register"), false) => Intent::Register,
            (Some("reconnect"), true) => Intent::Reconnect,
            _ => return Ok(conflict("reconnect")),
        };
        let location = account.begin(binding, intent).await.map_err(|_| constants::DOWN)?;
        (
            Flow::Plan {
                account: Box::new(account),
                expected,
                _lease: lease,
            },
            location,
            600,
        )
    } else {
        form.only(&["slot"])?;
        let verifier = Zeroizing::new(random());
        let state = random();
        let mut url = url::Url::parse("https://openrouter.ai/auth").map_err(|_| constants::DOWN)?;
        url.query_pairs_mut().extend_pairs([
            (
                "callback_url",
                format!("{}/auth/provider/callback", host.origin).as_str(),
            ),
            (
                "code_challenge",
                &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
            ),
            ("code_challenge_method", "S256"),
            ("state", &state),
            ("key_label", "TrogonAI local test"),
            ("expiration", "1-hour"),
            ("limit", "0.01"),
        ]);
        (Flow::Router { state, verifier }, url.to_string(), 300)
    };
    session.pending = Some(Pending {
        index,
        deadline: Instant::now() + Duration::from_secs(seconds),
        flow,
    });
    session.slots[index].error = None;
    Ok(Redirect::to(&location).into_response())
}

fn failure(error: Error) -> &'static str {
    match error {
        Error::WorkspaceScopeDenied => "workspace",
        Error::Timeout => "timeout",
        Error::Denied => "denied",
        Error::ClientMismatch | Error::AccountMismatch => "mismatch",
        Error::Permission => "scope",
        Error::RegistrationRequired | Error::AlreadyRegistered => "changed",
        Error::Configuration => "unavailable",
        _ => "failed",
    }
}

async fn finish_plan(
    host: &Host,
    index: usize,
    expected: &Installation,
    account: &Account,
    binding: Binding,
    receipt: &str,
) -> Result<Authorization, Error> {
    if host.installation(index).await.as_ref() != Ok(expected) {
        return Err(Error::RegistrationRequired);
    }
    let grant = account.finish(binding, receipt).await?;
    if host.installation(index).await.as_ref() != Ok(expected) {
        return Err(Error::RegistrationRequired);
    }
    if expected.registration.is_none() {
        let saved = installation::metadata(&host.home, index, Some((&expected.host_id, &grant.registration)))
            .await
            .map_err(|_| Error::Configuration)?;
        if saved.registration.as_ref() != Some(&grant.registration) {
            return Err(Error::AccountMismatch);
        }
    }
    Ok(Authorization::Plan(grant))
}

async fn exchange(code: &str, verifier: &str) -> Result<Authorization, ()> {
    #[derive(Deserialize)]
    struct Key {
        key: SecretString,
    }
    let client = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| ())?;
    let reply = client
        .post("https://openrouter.ai/api/v1/auth/keys")
        .json(&wire::KeyExchange {
            code,
            code_verifier: verifier,
            code_challenge_method: "S256",
        })
        .send()
        .await
        .map_err(|_| ())?;
    if !reply.status().is_success() {
        return Err(());
    }
    let body = Zeroizing::new(connection::limited(reply, 65536).await?);
    let key: Key = serde_json::from_slice(&body).map_err(|_| ())?;
    Ok(Authorization::Router(key.key))
}

pub(super) async fn finish(host: &Host, session: &mut Session, binding: Binding, form: &Form, manual: bool) -> Reply {
    let pending = session.pending.as_ref().ok_or(constants::BAD)?;
    let index = pending.index;
    let (result, location) = match &pending.flow {
        Flow::Plan { account, expected, .. } => {
            form.only(&["receipt"])?;
            if manual {
                return Err(constants::BAD);
            }
            let result = finish_plan(
                host,
                index,
                expected,
                account,
                binding,
                form.get("receipt").ok_or(constants::BAD)?,
            )
            .await;
            if matches!(result, Err(Error::Callback)) {
                return Err(constants::BAD);
            }
            (
                result.map_err(failure),
                format!("/provider-settings?chatgpt=returned&slot={}", constants::NAMES[index]),
            )
        }
        Flow::Router { state, verifier } => {
            form.only(&["code", "state", "error", "error_description"])?;
            if aws_lc_rs::constant_time::verify_slices_are_equal(
                state.as_bytes(),
                form.get("state").ok_or(constants::BAD)?.as_bytes(),
            )
            .is_err()
            {
                return Err(constants::BAD);
            }
            let result = match (form.get("error"), form.get("code")) {
                (Some("access_denied"), None) => Err("denied"),
                (Some(_), None) => Err("failed"),
                (None, Some(code)) if !code.is_empty() && code.len() <= 4096 && !code.contains(char::is_control) => {
                    #[cfg(test)]
                    if host.simulated {
                        Ok(Authorization::Router(
                            SecretString::new(local_stack_tests::rotated_access().to_owned()).unwrap(),
                        ))
                    } else {
                        exchange(code, verifier).await.map_err(|_| "failed")
                    }
                    #[cfg(not(test))]
                    exchange(code, verifier).await.map_err(|_| "failed")
                }
                _ => return Err(constants::BAD),
            };
            (
                result,
                [
                    "/provider-settings?oauth=returned",
                    "/provider-settings?oauth=returned&slot=work",
                ][index]
                    .to_string(),
            )
        }
    };
    session.pending.take();
    let slot = &mut session.slots[index];
    match result {
        Ok(auth @ Authorization::Plan(_)) if host.storage.is_some() => {
            let mut plan = host.plans[index].lock().await;
            match connect(host, auth, binding, index, session.expires).await {
                Ok(c) => plan.enrolled(c),
                Err(()) => slot.error = Some("failed"),
            }
        }
        Ok(auth) => match connect(host, auth, binding, index, session.expires).await {
            Ok(c) => slot.active = Some(Box::new(c)),
            Err(()) => slot.error = Some("failed"),
        },
        Err(error) => slot.error = Some(error),
    }
    let status = if manual { Code::NO_CONTENT } else { Code::SEE_OTHER };
    Ok((status, [(header::LOCATION, location)]).into_response())
}
