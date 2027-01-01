#[cfg(not(feature = "hosted"))]
wit_bindgen::generate!({world:"trial"});
#[cfg(feature = "hosted")]
wit_bindgen::generate!({world:"hosted"});
mod admission;
#[cfg(feature = "hosted")]
mod authority;
mod checkpoint;
use checkpoint::Checkpoint;
mod compose;
mod events;
mod plan;
mod recovery;
#[cfg(any(feature = "hosted", test))]
mod registry;
mod replay;
mod runtime;
mod shell;
mod store;
mod verify;
mod workspace;

use admission::Admission;
use anyhow::{Context, Result, ensure};
use compose::Settings;
use runtime::{GuestSession, Model, identity};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{cell::RefCell, path::Path, rc::Rc, sync::Arc};
use trogon::trial::provider::Script;
use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_output::session_event::{SessionEvent, SessionObserver};
use trogonai_harness_style::{SessionFiles, StyleSession};
use trogonai_harness_types::{ContentHash, HostProviderBinding, SessionId, TurnId};

const ROOT: &str = "/work";
const PRIVATE: &str = "/private";
const TASK: &str = "Change the port to 8080 and turn debugging off in app.conf. Preserve the comment and verify the result.";

struct Trial;
export!(Trial);

impl Guest for Trial {
    fn run(input: String) -> String {
        let result = run(&input).unwrap_or_else(|error| json!({"error":format!("{error:#}")}));
        hex::encode(result.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    None,
    Valid,
    Malformed,
}

use trogonai_harness_acp::prompt::permission_option::PermissionOption;
use trogonai_harness_output::session_event::PermissionRequestId;

struct Trace {
    pending: RefCell<Vec<(PermissionRequestId, PermissionOption)>>,
    mutate: bool,
    events: RefCell<Vec<Value>>,
    files: MemoryFileSystem,
    edit: Edit,
}
impl SessionObserver for Trace {
    fn observe(&self, session: &SessionId, turn: TurnId, event: SessionEvent) {
        if let SessionEvent::PermissionRequested {
            request_id,
            tool_name,
            arguments_json,
            ..
        } = &event
        {
            let args = serde_json::from_str::<Value>(arguments_json).unwrap_or_default();
            let permitted = match tool_name.as_str() {
                "bash" | "shell" => args["command"].as_str().is_some_and(|cmd| {
                    trogon::trial::utility::compile(cmd).is_ok_and(|steps| {
                        steps.iter().all(|s| {
                            self.mutate
                                || !matches!(
                                    s.action,
                                    trogon::trial::utility::Operation::Substitute(_)
                                )
                        })
                    })
                }),
                "edit" | "write" => self.mutate && args["path"] == "app.conf",
                "read" => args["path"] == "app.conf",
                _ => false,
            };
            #[cfg(feature = "hosted")]
            let permitted = permitted && authority::check().is_ok();
            self.pending.borrow_mut().push((
                *request_id,
                if permitted {
                    PermissionOption::AllowOnce
                } else {
                    PermissionOption::RejectOnce
                },
            ));
        }
        if let SessionEvent::ToolFinished { call_id, .. } = &event
            && call_id.as_str() == "action-0"
            && self.edit != Edit::None
        {
            let paths = SessionFiles::in_directory(Path::new(PRIVATE));
            if let Some(text) = self.files.snapshot(paths.transcript()) {
                let edited = match self.edit {
                    Edit::Valid => text.replace(TASK, &format!("{TASK} trial-adoption")),
                    _ => "[".into(),
                };
                let _ = self.files.clone().with_file(paths.transcript(), edited);
            }
        }
        self.events
            .borrow_mut()
            .push(json!({"session":session,"turn":turn,"event":event,
            "app":self.files.snapshot(workspace::APP)}));
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    case: String,
    registration: plan::Registration,
    plan: String,
    artifact: String,
    checkpoint: Option<String>,
    receipt: Option<String>,
}

fn run(input: &str) -> Result<Value> {
    ensure!(input.len() <= 1_000_000, "trial input too large");
    #[cfg(feature = "hosted")]
    if let Some(data) = input.strip_prefix("live-") {
        return replay::run(data, true);
    }
    #[cfg(feature = "hosted")]
    if let Some(data) = input.strip_prefix("registry-") {
        return registry::run(data);
    }
    if let Some(data) = input.strip_prefix("prepare-") {
        return admission::prepare(data);
    }
    if let Some(data) = input.strip_prefix("replay-") {
        return replay::run(data, false);
    }
    if let Some(data) = input.strip_prefix("shell-") {
        return shell::probe(data);
    }
    let input: Input = serde_json::from_slice(&hex::decode(input)?)?;
    futures_executor::block_on(execute(input))
}

async fn execute(input: Input) -> Result<Value> {
    let case = input.case.as_str();
    ensure!(
        matches!(
            case,
            "edit"
                | "interrupt"
                | "recover"
                | "edit-denied"
                | "compact"
                | "overlap"
                | "long-output"
                | "early"
                | "valid"
                | "malformed"
                | "bad-plan"
                | "bad-pin"
                | "file-allowed"
                | "file-denied"
                | "missing-tool"
        ),
        "unknown workload"
    );
    let reg = &input.registration;
    let agent = &reg.agent;
    let revision = reg.revision;
    let id = identity();
    let session = id.as_str();
    let refusal = |reason: &str| {
        json!({"case":case, "passed":true, "refused":reason,
        "agent":agent,"revision":revision,"session":session,"settings":reg.settings,"requests":[],"events":[],"captures":[]})
    };
    // Apply a fault only after the supplied plan has passed admission.
    let admitted = Admission::open(
        reg,
        session,
        ROOT,
        &input.artifact,
        &input.plan,
        input.checkpoint,
        input.receipt,
    )?;
    if matches!(case, "bad-plan" | "bad-pin") {
        let replaced = if case == "bad-plan" {
            plan::unknown_contract(&hex::decode(&input.plan)?)?
        } else {
            plan::encode(reg, session, ROOT, &"00".repeat(32))?
        };
        let error = plan::admit(&replaced, reg, session, ROOT, &input.artifact)
            .err()
            .context("invalid plan admitted")?;
        return Ok(refusal(&error.to_string()));
    }
    let settings = admitted.settings;
    let recovery = matches!(case, "interrupt" | "recover");
    ensure!(
        !recovery || (settings.file_tools && settings.completion && settings.system_guidance),
        "interruption trial requires file tools, system guidance and completion checks"
    );
    let saved = admitted.checkpoint;
    let resuming = saved.is_some();
    ensure!(
        !recovery || resuming == (case == "recover"),
        "interruption checkpoint required only for recovery"
    );
    let (store, files) = if let Some(c) = &saved {
        events::verify_change(&c.change, session, &c.app)?;
        ensure!(c.app == workspace::AFTER, "unexpected previous workspace");
        (
            store::Store::restore(&id, c.state.as_bytes()).await?,
            workspace::seed(&c.app),
        )
    } else {
        (store::Store::default(), workspace::seed(workspace::BEFORE))
    };
    let prior_claims = store.claims_used();
    ensure!(
        prior_claims == (resuming && settings.completion).then_some(u8::from(!recovery)),
        "restored contract differs from previous turn"
    );
    let first_step = if recovery && resuming {
        recovery::interrupted(store.journal(&id).await?.state())?
    } else {
        0
    };
    let mutate = !resuming && !case.ends_with("-denied");
    let shell = Arc::new(shell::Shell::new(files.clone(), ROOT, mutate));
    let guest = GuestSession {
        files: files.clone(),
        store,
        checks: Default::default(),
    };
    let style = settings.style(trogonai_harness_contracts::PermissionMode::Auto);
    let action =
        if !resuming && (matches!(case, "file-allowed" | "file-denied") || reg.is_registered()) {
            PermissionAction::Ask
        } else if mutate {
            PermissionAction::Allow
        } else {
            PermissionAction::Deny
        };
    let mut cfg = settings.launch(&style, shell.clone(), action)?;
    if case == "missing-tool" {
        cfg.tool_registry = Default::default();
        let error = settings
            .check_tools(&cfg)
            .err()
            .context("missing tool accepted")?;
        return Ok(refusal(&error.to_string()));
    }
    let invalid_timeout_accepted = cfg
        .tool_registry
        .tools()
        .find(|tool| tool.spec().name.as_str() == "bash")
        .map(|tool| {
            tool.validate(&json!({"command":"cat app.conf","description":"Read","timeout_s":0}))
                .is_ok()
        });
    let script = if resuming && !recovery {
        Script::Recall
    } else {
        match case {
            "compact" => Script::Compact,
            "early" => Script::Premature,
            "overlap" => Script::Overlap,
            "long-output" => Script::LongOutput,
            _ => Script::Edit,
        }
    };
    let model = Arc::new(Model {
        script,
        // Recreate the host-managed provider identity from the independently
        // admitted plan, including its pinned component, on both sides.
        binding: HostProviderBinding::new(ContentHash::of(input.plan.as_bytes())),
        first_step,
        interrupt: recovery && !resuming,
        requests: Default::default(),
        reviews: Default::default(),
    });
    let runtime = guest
        .open(
            cfg.with_stream_provider(model.clone()),
            settings.completion,
            resuming,
        )
        .await?;
    guest.store.bind(&runtime).await?;
    let workspace = Path::new(ROOT);
    let private = Path::new(PRIVATE);
    let active = if resuming {
        StyleSession::resume_in(&style, runtime, Arc::new(files.clone()), workspace, private)
            .await?
    } else {
        StyleSession::start_in(&style, runtime, Arc::new(files.clone()), workspace, private).await?
    };
    let trace = Rc::new(Trace {
        pending: Default::default(),
        mutate,
        events: Default::default(),
        files: files.clone(),
        edit: match case {
            "valid" => Edit::Valid,
            "malformed" => Edit::Malformed,
            _ => Edit::None,
        },
    });
    active.observe(trace.clone());
    if case == "compact" {
        for text in [
            "OLD-PORT-NOTE",
            "RECENT-DEBUG-NOTE",
            "/compact",
            "Recall both notes",
        ] {
            active.prompt(text).await?;
        }
        active.close();
        let requests = model.requests.lock().unwrap_or_else(|e| e.into_inner());
        let history = |step: usize| {
            requests
                .get(step)
                .map(|q| q["messages"].to_string())
                .unwrap_or_default()
        };
        let passed = requests.len() == 4
            && history(2).contains("OLD-PORT-NOTE")
            && history(2).contains("Context compaction request from the harness")
            && !history(3).contains("OLD-PORT-NOTE")
            && history(3).contains("RECENT-DEBUG-NOTE")
            && history(3).contains("COMPACTED-PORT")
            && workspace::matches(&files, false)
            && shell.captures().is_empty();
        return Ok(
            json!({"case":case,"passed":passed,"settings":settings,"requests":*requests,
            "events":*trace.events.borrow(),"session":session,"agent":agent,"revision":revision,"plan":input.plan,"app":files.snapshot(workspace::APP),"mutate":mutate}),
        );
    }
    let reply = {
        let mut prompt = std::pin::pin!(async {
            if recovery && resuming {
                active.resume_in_fresh_host().await
            } else {
                active
                    .prompt(if resuming { "What changed?" } else { TASK })
                    .await
            }
        });
        std::future::poll_fn(|cx| {
            let result = prompt.as_mut().poll(cx);
            for (id, choice) in trace.pending.take() {
                #[cfg(feature = "hosted")]
                let choice = if authority::check().is_ok() {
                    choice
                } else {
                    PermissionOption::RejectOnce
                };
                let receipt =
                    active.respond_permission(&format!("permission-{}", id.get()), id, choice);
                if receipt.disposition != trogonai_harness_acp::embedding::Disposition::Accepted {
                    return std::task::Poll::Ready(Err(
                        trogonai_harness_style::StyleSessionError::Failed(
                            "permission response refused".into(),
                        ),
                    ));
                }
                cx.waker().wake_by_ref();
            }
            if result.is_pending()
                && model.interrupt
                && model
                    .requests
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .len()
                    == recovery::FINAL_STEP as usize + 1
            {
                // Drop the in-flight prompt without letting it finish the turn.
                return std::task::Poll::Ready(Ok(None));
            }
            result.map(|reply| reply.map(Some))
        })
        .await
    };
    active.close();
    let interrupted = matches!(reply, Ok(None));
    if recovery {
        let journal = guest.store.journal(&id).await?;
        if resuming {
            if let Ok(Some(reply)) = &reply {
                recovery::finished(journal.state(), &reply.answer)?;
            }
        } else {
            ensure!(interrupted, "provider interruption did not occur");
            recovery::interrupted(journal.state())?;
        }
    }
    let app = files.snapshot(workspace::APP).context("app.conf missing")?;
    let requests = model
        .requests
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let reviews = model
        .reviews
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let checks = guest
        .checks
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let events = trace.events.take();
    let captures = shell.captures();
    let facts = events::project(&events, &captures);
    let checkpoint = if reply.is_ok() && (!resuming || recovery) && workspace::matches(&files, true)
    {
        Some(
            Checkpoint {
                plan: input.plan.clone(),
                app: app.clone(),
                change: facts
                    .as_ref()
                    .ok()
                    .and_then(|events| events.iter().find(|e| e["type"] == "FileChanged"))
                    .and_then(|e| e["wire"].as_str())
                    .or_else(|| saved.as_ref().map(|c| c.change.as_str()))
                    .context("missing file change receipt")?
                    .into(),
                state: String::from_utf8(guest.store.snapshot().await?)?,
            }
            .pack()?,
        )
    } else {
        None
    };
    let workspace_verified = workspace::matches(&files, true) || workspace::matches(&files, false);
    let receipt = checkpoint.as_deref().map(Checkpoint::digest);
    let mut record = json!({
        "agent":agent, "revision":revision, "case":case, "settings":settings, "plan":input.plan,
        "mutate":mutate, "file_rule":action.label(), "session":session, "resume":resuming,
        "prior_claims":prior_claims, "claims":guest.store.claims_used(), "checks":checks,
        "invalid_timeout_s_accepted":invalid_timeout_accepted,
        "requests":requests, "reviews":reviews, "captures":captures, "events":events,
        "facts":facts.as_ref().ok(), "projection_error":facts.err().map(|e|e.to_string()),
        "workspace_verified":workspace_verified, "app":app, "checkpoint":checkpoint, "receipt":receipt,
        "reply":reply.as_ref().ok().and_then(Option::as_ref).map(|r|&r.answer),"failure":reply.err().map(|e|e.to_string())
    });
    if recovery {
        record["interrupted"] = interrupted.into();
    }
    match verify::check(&record, settings) {
        Ok(()) => record["passed"] = true.into(),
        Err(error) => {
            record["passed"] = false.into();
            record["checkpoint"] = Value::Null;
            record["receipt"] = Value::Null;
            record["reason"] = error.to_string().into();
        }
    }
    Ok(record)
}
