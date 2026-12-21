use super::*;

pub(super) struct InteractiveRegistryFactory {
    pub(super) managed_skills_dir: PathBuf,
    pub(super) working_directory: PathBuf,
    pub(super) skill_authorities: trogonai_harness_skills::SharedSymlinkAuthorities,
    pub(super) install: InstallSeams,
    pub(super) managed_executions: Arc<trogonai_harness_tooling::managed_execution::Runtime>,
    pub(super) writable: Arc<Mutex<Option<trogonai_harness_session::NativeWritableSession>>>,
    pub(super) sessions_root: PathBuf,
    pub(super) entropy: Arc<dyn Entropy>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) login_shell: Option<PathBuf>,
    pub(super) worker: Arc<Mutex<WorkerRuntime>>,
    pub(super) transcript: Arc<Mutex<TranscriptRuntime>>,
    pub(super) timer: Arc<dyn Timer>,
    pub(super) tracer: Arc<Tracer>,
    pub(super) cancel: CancelToken,
    pub(super) startup: Arc<Mutex<Option<Arc<StartupState>>>>,
}

impl InteractiveRegistryFactory {
    pub(super) fn assert_owned_factory() {
        fn owned<T: Send + Sync + 'static>() {}
        owned::<Self>();
    }

    pub(super) fn build(
        &self,
    ) -> Result<
        (
            Registry,
            Arc<trogonai_harness_cli::ask::subagent_provider::AskSubagentProvider<NativeHttpTransport>>,
        ),
        String,
    > {
        Self::assert_owned_factory();
        let mut registry = builtin_registry_sharing(
            self.managed_skills_dir.clone(),
            self.skill_authorities.clone(),
            trogonai_harness_skills::SkillLoadLog::default(),
        );
        trogonai_harness_cli::tool_component_selection::register(
            &mut registry,
            &self.working_directory,
            Arc::clone(&self.clock),
            Arc::clone(&self.tracer),
        )?;
        let source = trogonai_harness_tools::shell::ShellTerminalSource::new(
            Arc::clone(&self.writable) as Arc<dyn trogonai_harness_tools::shell::TerminalOwnerSession>,
            self.sessions_root.clone(),
            trogonai_harness_terminal::TransportRole::Interactive,
            Arc::clone(&self.tracer),
        )
        .map_err(|error| error.to_string())?;
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "terminal objects remain local to their calling thread"
        )]
        let source = Arc::new(source);
        let mut shell = trogonai_harness_tools::shell::ShellTool::new()
            .served_by(Arc::clone(&self.managed_executions))
            .spilling_to(Arc::new(native_worker::SessionCommandArtifacts::capture(
                &self.writable,
                Arc::clone(&self.clock),
                Arc::clone(&self.tracer),
            )))
            .spilling_replay_to(Arc::new(
                trogonai_harness_tools::session_replay::SessionReplayStore::following(
                    Arc::clone(&self.writable),
                    Arc::clone(&self.entropy),
                ),
            ))
            .terminal_served_by(source);
        if let Some(login_shell) = &self.login_shell {
            shell = shell.login_shell(login_shell);
        }
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "shell objects remain local to their calling thread"
        )]
        let shell_session = Arc::new(shell.session());
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "shell objects remain local to their calling thread"
        )]
        let shell = Arc::new(shell);
        registry.register(shell).map_err(|error| error.to_string())?;
        registry.register(shell_session).map_err(|error| error.to_string())?;
        let subagent_provider = trogonai_harness_cli::ask::subagent_provider::AskSubagentProvider::new();
        trogonai_harness_cli::ask::subagent_registry::register_native_subagent_tool(
            &mut registry,
            Arc::clone(&subagent_provider),
            false,
        );
        register_install_skill_with_seams(
            &mut registry,
            self.managed_skills_dir.clone(),
            InstallSeams {
                locks: self.install.locks.clone(),
                entropy: Arc::clone(&self.install.entropy),
                timer: Arc::clone(&self.install.timer),
                fetcher: Arc::clone(&self.install.fetcher),
                scratch_root: self.install.scratch_root.clone(),
            },
        );
        register_ask_user_question_interactive(
            &mut registry,
            &self.worker,
            &self.transcript,
            &self.timer,
            &self.tracer,
            &self.cancel,
        )?;
        native_web::register_native_web_tools(
            &mut registry,
            Arc::new(native_web::NativeGatewaySearchProvider::from_seam(
                Arc::new(native_web::LiveStartupCredentialSeam::new(Arc::clone(&self.startup))),
                NativeHttpTransport::new(),
            )),
            Arc::clone(&self.tracer),
            Arc::clone(&self.clock),
            Arc::clone(&self.timer),
        );
        Ok((registry, subagent_provider))
    }
}
