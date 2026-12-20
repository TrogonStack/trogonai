//! A cancellable launch that fails before its command starts: once nothing of it can run, its record ends, so a retry and
//! a cancellation get a definite answer instead of a pending one that lasts as long as the lease.

use super::command_custody::faults::Fault;
use super::command_custody::{Owner, Phase, Record};
use super::*;

/// Prints whether the marker exists and how many processes still carry the execution id.
const LEFT_BEHIND: &str = r#"import fs from 'node:fs';const [marker,id]=process.argv.slice(1);let held=0;for(const pid of fs.readdirSync('/proc')){if(!/^\d+$/.test(pid)||Number(pid)===process.pid)continue;try{if(fs.readFileSync('/proc/'+pid+'/cmdline','utf8').includes(id))held++;}catch(error){if(error.code!=='ENOENT'&&error.code!=='ESRCH')throw error;}}process.stdout.write(JSON.stringify({started:fs.existsSync(marker),held}));"#;

fn conflicts() -> impl Iterator<Item = Fault> {
    (0..trogon_sandbox_protocol::MAX_CUSTODY_ATTEMPTS).map(|_| Fault::Conflict)
}

fn marker(key: &str) -> String {
    format!("/tmp/{key}-started")
}

/// Bounds a wait that only the code under test can end.
async fn within<E: std::error::Error + Send + Sync + 'static>(
    wait: impl Future<Output = Result<(), E>>,
) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(30), wait).await??;
    Ok(())
}

impl Fixture {
    fn faults(&self, faults: impl IntoIterator<Item = Fault>) {
        self.provider.command_custody.faults.script(faults);
    }

    /// A command that writes its marker as soon as it starts, and then stays.
    fn marking(&self, key: &str) -> anyhow::Result<RunCommandRequest> {
        self.request(
            key,
            vec![
                "node".into(),
                "--input-type=module".into(),
                "-e".into(),
                "import fs from 'node:fs';fs.writeFileSync(process.argv[1],'started');setInterval(()=>{},1000)".into(),
                marker(key),
            ],
        )
    }

    /// The same command in a directory the container does not have, so its engine refuses to start the supervisor.
    fn refused(&self, key: &str) -> anyhow::Result<RunCommandRequest> {
        let mut request = self.marking(key)?;
        request.cwd = Some("/missing-directory".into());
        Ok(request)
    }

    async fn denied(&self, request: &RunCommandRequest) -> anyhow::Result<String> {
        match self.run(request).await? {
            RunCommandResponse::Denied(error) => Ok(error.to_string()),
            other => anyhow::bail!("launch was not refused: {other:?}"),
        }
    }

    async fn started(
        &self,
        request: &RunCommandRequest,
    ) -> anyhow::Result<trogon_sandbox_contract::RunCommandStartedResponse> {
        match self.run(request).await? {
            RunCommandResponse::Started(started) => Ok(started),
            other => anyhow::bail!("launch did not start: {other:?}"),
        }
    }

    async fn cancel(&self, key: &str) -> anyhow::Result<CancelCommandLaunchResponse> {
        let request = CancelCommandLaunchRequest {
            lease_id: self.lease.clone(),
            launch_key: LaunchKey::new(key)?,
        };
        let subject = format!(
            "sandbox.provider.local_docker.cancel_command_launch.{}",
            self.lease.as_str()
        );
        let payload = serde_json::to_vec(&request)?;
        let header = self.signer.sign_verb(&subject, &payload, &self.scope)?;
        let scope =
            self.verifier
                .verify_verb_scope(&subject, &header, &payload, false, std::time::SystemTime::now())?;
        Ok(self
            .provider
            .cancel_controlled_command(&request, &scope, &subject, &payload)
            .await)
    }

    async fn record(&self, key: &str) -> anyhow::Result<Record> {
        let active = self
            .provider
            .active
            .lock()
            .await
            .get(self.lease.as_str())
            .cloned()
            .context("registration missing")?;
        let owner = Owner {
            tenant: active.request.tenant.clone(),
            lease_id: self.lease.clone(),
            container_id: active.container_id,
            worker_id: self.provider.worker_id.clone(),
            registration_id: active.registration_id,
            target: active.dispatch_target,
        };
        let stored = self
            .provider
            .command_custody
            .load(&owner, &LaunchKey::new(key)?)
            .await?;
        Ok(stored.context("custody record missing")?.record)
    }

    /// The command never started, and neither it nor its supervisor is in the container any more.
    async fn left_nothing(&self, key: &str) -> anyhow::Result<()> {
        let record = self.record(key).await?;
        let execution_id = record.execution_id.context("record has no execution")?;
        let observed = self
            .probe(LEFT_BEHIND, vec![marker(key), execution_id.as_str().into()])
            .await?;
        ensure!(
            observed.exit_code == 0 && observed.stdout == br#"{"started":false,"held":0}"#,
            "failed launch left something behind: {}{}",
            String::from_utf8_lossy(&observed.stdout),
            String::from_utf8_lossy(&observed.stderr)
        );
        Ok(())
    }

    /// A retry learns that the launch failed, and a cancellation, also a repeated one, that nothing was left to cancel.
    async fn ended(&self, request: &RunCommandRequest) -> anyhow::Result<()> {
        let key = request.launch_key.as_ref().context("launch key")?.as_str();
        let retried = self.denied(request).await?;
        ensure!(
            retried.contains("failed before its command started"),
            "retry was told: {retried}"
        );
        for _ in 0..2 {
            let canceled = self.cancel(key).await?;
            ensure!(
                canceled == CancelCommandLaunchResponse::Canceled { execution_id: None },
                "cancellation was told: {canceled:?}"
            );
        }
        let retried = self.denied(request).await?;
        ensure!(
            retried.contains("was canceled"),
            "retry after cancellation was told: {retried}"
        );
        Ok(())
    }
}

/// The engine refuses the working directory. A named process must not stay reserved by the launch that never ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires SANDBOX_DOCKER_COMMAND_SUPERVISOR, Docker, cached node:22-bookworm-slim and NATS; run with --ignored"]
async fn a_launch_the_engine_refuses_ends_and_frees_its_process_name() -> anyhow::Result<()> {
    let fixture = Fixture::new(Isolation::Default).await?;
    let observed = async {
        let named = |mut request: RunCommandRequest| -> anyhow::Result<RunCommandRequest> {
            let mut value = serde_json::to_value(&request)?;
            value["process"] = serde_json::json!({ "name": "server" });
            request = serde_json::from_value(value)?;
            Ok(request)
        };
        let refused = named(fixture.refused("refused")?)?;
        fixture.denied(&refused).await?;
        fixture.ended(&refused).await?;
        fixture.left_nothing("refused").await?;
        let started = fixture.started(&named(fixture.marking("replacement")?)?).await?;
        ensure!(
            started.origin == trogon_sandbox_contract::CommandLaunchOrigin::Created,
            "a failed launch kept its process name"
        );
        ensure!(matches!(fixture.cancel("replacement").await?, CancelCommandLaunchResponse::Canceled { execution_id: Some(id) } if id == started.execution_id));
        Ok(())
    }
    .await;
    fixture.finish(observed).await
}

/// The supervisor itself runs, and refuses a command it can never execute before it is ready.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires SANDBOX_DOCKER_COMMAND_SUPERVISOR, Docker, cached node:22-bookworm-slim and NATS; run with --ignored"]
async fn a_launch_the_supervisor_refuses_ends() -> anyhow::Result<()> {
    let fixture = Fixture::new(Isolation::Default).await?;
    let observed = async {
        let mut request = fixture.marking("unpreparable")?;
        request.command.push("nul\0byte".into());
        fixture.denied(&request).await?;
        fixture.ended(&request).await?;
        fixture.left_nothing("unpreparable").await
    }
    .await;
    fixture.finish(observed).await
}

/// The cancellation finds the launch still preparing and answers pending. The settlement must not overwrite it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires SANDBOX_DOCKER_COMMAND_SUPERVISOR, Docker, cached node:22-bookworm-slim and NATS; run with --ignored"]
async fn a_cancel_and_a_failed_launch_never_overwrite_each_other() -> anyhow::Result<()> {
    let fixture = Fixture::new(Isolation::Default).await?;
    let observed = async {
        let request = fixture.refused("cancel-first")?;
        let (hold, reached, resume) = Fault::hold();
        fixture.faults([Fault::Pass, hold]);
        let (denied, canceled) = tokio::join!(fixture.denied(&request), async {
            within(reached).await.context("the failed launch never settled")?;
            let canceled = fixture.cancel("cancel-first").await;
            let _ = resume.send(());
            canceled
        });
        denied?;
        ensure!(matches!(canceled?, CancelCommandLaunchResponse::Pending { .. }));
        let record = fixture.record("cancel-first").await?;
        ensure!(
            record.phase == Phase::Canceled && record.cancel_requested,
            "settled as {:?}",
            record.phase
        );
        ensure!(fixture.cancel("cancel-first").await? == CancelCommandLaunchResponse::Canceled { execution_id: None });

        let request = fixture.refused("failure-first")?;
        let (settle, settling, settled) = Fault::hold();
        let (intent, intending, intended) = Fault::hold();
        fixture.faults([Fault::Pass, settle, intent]);
        let (denied, canceled) = tokio::join!(
            async {
                let denied = fixture.denied(&request).await;
                let _ = intended.send(());
                denied
            },
            async {
                within(settling).await.context("the failed launch never settled")?;
                tokio::join!(fixture.cancel("failure-first"), async {
                    let _ = within(intending).await;
                    let _ = settled.send(());
                })
                .0
            }
        );
        denied?;
        ensure!(canceled? == CancelCommandLaunchResponse::Canceled { execution_id: None });
        Ok(())
    }
    .await;
    fixture.finish(observed).await
}

/// The store stays out of reach, so the record keeps its phase and nothing is claimed about the launch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires SANDBOX_DOCKER_COMMAND_SUPERVISOR, Docker, cached node:22-bookworm-slim and NATS; run with --ignored"]
async fn a_failed_launch_that_cannot_be_recorded_stays_pending() -> anyhow::Result<()> {
    let fixture = Fixture::new(Isolation::Default).await?;
    let observed = async {
        for (key, faults) in [("unwritable", vec![Fault::Fail]), ("contended", conflicts().collect())] {
            fixture.faults(std::iter::once(Fault::Pass).chain(faults));
            fixture.denied(&fixture.refused(key)?).await?;
            ensure!(fixture.record(key).await?.phase == Phase::Preparing);
            ensure!(matches!(
                fixture.cancel(key).await?,
                CancelCommandLaunchResponse::Pending { .. }
            ));
        }
        Ok(())
    }
    .await;
    fixture.finish(observed).await
}

/// The worker does not learn that its launch is preparing, and nothing was started for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires SANDBOX_DOCKER_COMMAND_SUPERVISOR, Docker, cached node:22-bookworm-slim and NATS; run with --ignored"]
async fn a_launch_whose_preparation_is_unconfirmed_ends() -> anyhow::Result<()> {
    let fixture = Fixture::new(Isolation::Default).await?;
    let observed = async {
        for (key, fault) in [("lost-reply", Fault::LoseReply), ("unwritten", Fault::Fail)] {
            let request = fixture.marking(key)?;
            fixture.faults([fault]);
            fixture.denied(&request).await?;
            fixture.ended(&request).await?;
            fixture.left_nothing(key).await?;
        }
        Ok(())
    }
    .await;
    fixture.finish(observed).await
}

/// The supervisor holds the command at its gate when the launch cannot be bound, marked as running, or released.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires SANDBOX_DOCKER_COMMAND_SUPERVISOR, Docker, cached node:22-bookworm-slim and NATS; run with --ignored"]
async fn a_launch_that_fails_before_its_release_is_withdrawn_and_ends() -> anyhow::Result<()> {
    let fixture = Fixture::new(Isolation::Default).await?;
    let observed = async {
        let cases = [
            (
                "unbound",
                [Fault::Pass].into_iter().chain(conflicts()).collect::<Vec<_>>(),
            ),
            ("bound-unconfirmed", vec![Fault::Pass, Fault::LoseReply]),
            ("not-running", vec![Fault::Pass, Fault::Pass, Fault::Conflict]),
            ("running-unconfirmed", vec![Fault::Pass, Fault::Pass, Fault::LoseReply]),
        ];
        for (key, faults) in cases {
            let request = fixture.marking(key)?;
            fixture.faults(faults);
            fixture.denied(&request).await.with_context(|| key.to_owned())?;
            fixture.left_nothing(key).await.with_context(|| key.to_owned())?;
            fixture.ended(&request).await.with_context(|| key.to_owned())?;
        }
        let request = fixture.marking("unreleased")?;
        let (hold, reached, resume) = Fault::hold();
        fixture.faults([Fault::Pass, Fault::Pass, hold]);
        let (denied, closed) = tokio::join!(fixture.denied(&request), async {
            within(reached)
                .await
                .context("the launch was never marked as running")?;
            for controlled in fixture.provider.controlled_executions.lock().await.values() {
                controlled.controller.close();
            }
            let _ = resume.send(());
            Ok::<_, anyhow::Error>(())
        });
        closed?;
        denied?;
        fixture.left_nothing("unreleased").await?;
        fixture.ended(&request).await
    }
    .await;
    fixture.finish(observed).await
}

/// The cancellation is recorded between the binding and the release, so the launch ends as canceled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires SANDBOX_DOCKER_COMMAND_SUPERVISOR, Docker, cached node:22-bookworm-slim and NATS; run with --ignored"]
async fn a_cancel_between_binding_and_release_ends_the_launch_as_canceled() -> anyhow::Result<()> {
    let fixture = Fixture::new(Isolation::Default).await?;
    let observed = async {
        let request = fixture.marking("overtaken")?;
        let (hold, reached, resume) = Fault::hold();
        fixture.faults([Fault::Pass, Fault::Pass, hold]);
        let (denied, canceled) = tokio::join!(fixture.denied(&request), async {
            within(reached)
                .await
                .context("the launch was never marked as running")?;
            let (canceled, ()) = tokio::join!(fixture.cancel("overtaken"), async {
                let _ = within(async {
                    while !fixture
                        .record("overtaken")
                        .await
                        .is_ok_and(|record| record.cancel_requested)
                    {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Ok::<_, std::convert::Infallible>(())
                })
                .await;
                let _ = resume.send(());
            });
            canceled
        });
        denied?;
        let canceled = canceled?;
        ensure!(
            canceled == CancelCommandLaunchResponse::Canceled { execution_id: None },
            "cancellation was told: {canceled:?}"
        );
        fixture.left_nothing("overtaken").await
    }
    .await;
    fixture.finish(observed).await
}

/// The settlement could not be written, so the cancellation finds a bound launch whose supervisor is already gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires SANDBOX_DOCKER_COMMAND_SUPERVISOR, Docker, cached node:22-bookworm-slim and NATS; run with --ignored"]
async fn a_cancel_settles_a_withdrawn_launch_that_was_left_bound() -> anyhow::Result<()> {
    let fixture = Fixture::new(Isolation::Default).await?;
    let observed = async {
        let request = fixture.marking("left-bound")?;
        fixture.faults([Fault::Pass, Fault::Pass, Fault::Conflict, Fault::Fail]);
        fixture.denied(&request).await?;
        ensure!(fixture.record("left-bound").await?.phase == Phase::Bound);
        let canceled = fixture.cancel("left-bound").await?;
        ensure!(
            matches!(
                canceled,
                CancelCommandLaunchResponse::Canceled { execution_id: Some(_) }
            ),
            "cancellation was told: {canceled:?}"
        );
        fixture.left_nothing("left-bound").await
    }
    .await;
    fixture.finish(observed).await
}
