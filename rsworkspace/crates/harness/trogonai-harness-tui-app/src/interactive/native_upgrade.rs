use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use trogonai_harness_host::{Entropy, Environment, Host, RunningExecutable, Timer};
use trogonai_harness_types::Channel;
use trogonai_harness_upgrade::{AutoUpgrade, CurrentBuild, UpgradeHost};

pub(super) struct OwnedHost {
    pub host: Host,
    pub entropy: Arc<dyn Entropy>,
    pub environment: Arc<dyn Environment>,
    pub executable: Arc<dyn RunningExecutable>,
    pub timer: Arc<dyn Timer>,
}

#[derive(Default)]
pub(super) struct Runtime {
    upgrade: Mutex<Option<Arc<AutoUpgrade>>>,
    executable: Mutex<Option<Arc<dyn RunningExecutable>>>,
    join: Mutex<Option<JoinHandle<()>>>,
    confirmation: AtomicBool,
}

impl Runtime {
    pub fn start(
        &self,
        upgrade: Arc<AutoUpgrade>,
        build: CurrentBuild<'_>,
        channel: Channel,
        host: OwnedHost,
    ) -> Result<(), String> {
        let mut slot = self.upgrade.lock().map_err(|_| "upgrade lock poisoned")?;
        if slot.is_some() {
            return Ok(());
        }
        if host.host.process().is_none() {
            return Err("upgrade process capability is unavailable".to_owned());
        }
        upgrade.configure_channel(channel);
        let current_channel = build.channel();
        let version = build.version().to_owned();
        let revision = build.revision().to_owned();
        let worker_upgrade = Arc::clone(&upgrade);
        let executable = Arc::clone(&host.executable);
        let join = std::thread::Builder::new()
            .name("trogonai-auto-upgrade".to_owned())
            .spawn(move || {
                let Some(processes) = host.host.process() else {
                    return;
                };
                let borrowed = UpgradeHost {
                    http: host.host.http(),
                    files: host.host.files(),
                    processes,
                    entropy: host.entropy.as_ref(),
                    environment: host.environment.as_ref(),
                    executable: host.executable.as_ref(),
                    timer: host.timer.as_ref(),
                };
                let current = CurrentBuild::new(current_channel, &version, &revision);
                futures_executor::block_on(worker_upgrade.run_loop(&borrowed, &current));
            })
            .map_err(|error| error.to_string())?;
        *self.join.lock().map_err(|_| "upgrade join lock poisoned")? = Some(join);
        *self.executable.lock().map_err(|_| "upgrade executable lock poisoned")? = Some(executable);
        *slot = Some(upgrade);
        Ok(())
    }

    pub fn upgrade(&self) -> Option<Arc<AutoUpgrade>> {
        self.upgrade.lock().ok()?.clone()
    }

    pub fn executable(&self) -> Option<Arc<dyn RunningExecutable>> {
        self.executable.lock().ok()?.clone()
    }

    pub fn confirm_apply(&self) -> bool {
        self.confirmation.swap(true, Ordering::SeqCst)
    }

    pub fn cancel_confirmation(&self) -> bool {
        self.confirmation.swap(false, Ordering::SeqCst)
    }

    pub fn stop(&self) {
        self.cancel_confirmation();
        if let Some(upgrade) = self.upgrade() {
            upgrade.stop();
        }
        let join = self.join.lock().ok().and_then(|mut slot| slot.take());
        if let Some(join) = join {
            let deadline = Instant::now() + Duration::from_millis(1500);
            while !join.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if join.is_finished() {
                let _ = join.join();
            }
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(super) struct ActionError(pub String);

impl trogonai_harness_upgrade::UpgradeActionError for ActionError {
    fn error_name(&self) -> &'static str {
        "SessionPersistenceUnavailable"
    }
}

pub(super) struct Apply<'app, 'host> {
    pub runtime: &'app super::NativeAppRuntimeComposition<'host>,
    pub upgrade: Arc<AutoUpgrade>,
    pub readiness: trogonai_harness_upgrade::UpgradeReadiness,
    pub prepared: Result<(), String>,
}

impl trogonai_harness_upgrade::AppUpgradeRuntime for Apply<'_, '_> {
    type Error = ActionError;

    fn auto_upgrade_enabled(&self) -> bool {
        true
    }

    fn upgrade_state(&self) -> trogonai_harness_upgrade::State {
        self.upgrade.state()
    }

    fn take_upgrade_render_dirty(&self) -> bool {
        self.upgrade.take_render_dirty()
    }

    fn upgrade_readiness(&self) -> trogonai_harness_upgrade::UpgradeReadiness {
        self.readiness
    }

    fn prepare_resume_handoff(&mut self) -> Result<(), Self::Error> {
        self.prepared.clone().map_err(ActionError)
    }

    fn request_upgrade_relaunch(&mut self, executable_path: &std::path::Path) -> Result<(), Self::Error> {
        self.upgrade.request_relaunch(executable_path);
        Ok(())
    }

    fn request_upgrade_resume_handoff(&mut self) {
        self.runtime
            .session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .request_upgrade_resume_handoff();
    }

    fn write_upgrade_notice(&mut self, notice: trogonai_harness_types::SemanticNotice) -> Result<(), Self::Error> {
        trogonai_harness_core::app::AppRuntimeComposition::write_domain_notice(self.runtime, notice, true)
            .map_err(ActionError)
    }

    fn request_footer_render(&mut self) {
        if let Ok(mut transcript) = self.runtime.transcript.lock() {
            transcript
                .render_requests
                .request(trogonai_harness_render::render_request::Reason::Footer);
        }
    }

    fn request_exit(&mut self) {}
}

impl super::NativeAppRuntimeComposition<'_> {
    pub(super) async fn prepare_upgrade_handoff(&self) -> Result<(), String> {
        self.park_turn_writable();
        self.publish_parked_finished_prompt()?;
        let (mut writable, current) = {
            let mut persistence = self
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned")?;
            let mut session = self.session.lock().map_err(|_| "session runtime lock poisoned")?;
            let writable = persistence
                .writable()
                .ok_or_else(|| "the conversation has no writable session".to_owned())?;
            let totals = (
                writable.state().total_input_tokens,
                writable.state().total_output_tokens,
            );
            let now = trogonai_harness_types::UnixMillis::from_system_time(self.clock.now())
                .ok_or_else(|| "session clock is outside the durable timestamp range".to_owned())?;
            let current = persistence
                .snapshot_current_state(&mut session, totals.0, totals.1, now)
                .map_err(|error| error.to_string())?;
            let writable = persistence
                .replace_writable(None)
                .ok_or_else(|| "the conversation has no writable session".to_owned())?;
            (writable, current)
        };
        let host = trogonai_harness_session::writable::SessionHost {
            clock: &self.clock_handle,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel: &self.cancel,
            tracer: &self.tracer,
        };
        let options = trogonai_harness_session::log::Options::default();
        let result = async {
            if writable.degraded_tail().is_some() {
                writable
                    .retry_degraded_with_state_replacement(current.clone(), &options, &host)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            writable
                .commit_state_replacement(
                    current,
                    trogonai_harness_session::ReplacementReason::Compaction,
                    trogonai_harness_session::log::FailedTailDisposition::RetryExpectedTail,
                    &options,
                    &host,
                )
                .await
                .map_err(|error| error.to_string())?;
            writable
                .validate_resume_boundary(&options, &host)
                .await
                .map_err(|error| error.to_string())
        }
        .await;
        self.session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace_writable(Some(writable));
        result
    }
}

#[cfg(test)]
pub(super) mod tests;
