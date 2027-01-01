use crate::{ROOT, shell::Shell};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Arc};
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_agent::{builtin_prompt::AgentDefinition, launch_config::LaunchConfig};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::{PermissionAction, PermissionMode, Tool};
use trogonai_harness_freehand::freehand;
use trogonai_harness_gateway::{ChatUrl, GatewayProvider};
use trogonai_harness_host::{NoSecretStore, memory::OfflineTransport};
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_pi::pi;
use trogonai_harness_style::{
    BashTool, ComposeInputs, InstructionPlacement, Style, compose_with_tools,
};
use trogonai_harness_tools::browser_workspace::ToolBuild;
use trogonai_harness_types::ModelId;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Opening {
    Builtin,
    Pi,
    FreeHand,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Command {
    Workspace,
    Pi,
    FreeHand,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum History {
    Builtin,
    Pi,
    FreeHand,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub opening: Opening,
    pub command: Command,
    pub history: History,
    pub file_tools: bool,
    pub transcript: bool,
    pub system_guidance: bool,
    pub completion: bool,
}

impl Settings {
    pub fn style(self, permission: PermissionMode) -> Style {
        let mut style = match self.opening {
            Opening::Pi => pi(),
            Opening::FreeHand => freehand(),
            Opening::Builtin => Style {
                name: "TrogonAI",
                definition: |_| AgentDefinition::builtin(),
                tools: |_| vec![],
                instruction_files: &["AGENTS.md"],
                history: Default::default(),
                pacing: Default::default(),
                turn_policy: Default::default(),
                steps: MaxAgentSteps::from_count(64),
                effort: Default::default(),
                notes_review: true,
                ..pi()
            },
        };
        style.instruction_placement = if self.system_guidance {
            InstructionPlacement::InSystemPrompt
        } else {
            InstructionPlacement::BeforeFirstPrompt
        };
        let summary = match self.history {
            History::Builtin => (Default::default(), None),
            History::Pi => (pi().history, pi().turn_policy.responses_summary),
            History::FreeHand => (freehand().history, freehand().turn_policy.responses_summary),
        };
        (style.history, style.turn_policy.responses_summary) = summary;
        style.permission = permission;
        style.call_hook = if self.transcript {
            freehand().call_hook
        } else {
            None
        };
        style
    }

    fn tools(self, shell: Arc<Shell>) -> Result<Vec<Arc<dyn Tool>>> {
        if self.command == Command::Workspace {
            ensure!(
                !self.file_tools,
                "workspace shell cannot register file tools"
            );
            return Ok(ToolBuild::BrowserWorkspace(Some(shell))
                .registry()
                .tools()
                .cloned()
                .collect());
        }
        self.bash_tools("the current user", |tool| {
            tool.with_workspace_shell(shell.clone())
        })
    }

    pub fn bash_tools(
        self,
        label: &str,
        bind: impl FnOnce(BashTool) -> BashTool,
    ) -> Result<Vec<Arc<dyn Tool>>> {
        let selected = match self.command {
            Command::Workspace => anyhow::bail!("workspace shell binding unavailable"),
            Command::Pi => trogonai_harness_pi::tools_with_bash(pi().output, bind),
            Command::FreeHand => {
                trogonai_harness_freehand::tools_with_account(freehand().output, label, bind)
            }
        };
        let bash = selected
            .into_iter()
            .find(|t| t.spec().name.as_str() == "bash")
            .context("bash missing")?;
        if !self.file_tools {
            return Ok(vec![bash]);
        }
        let mut tools = (pi().tools)(pi().output);
        let slot = tools
            .iter_mut()
            .find(|t| t.spec().name.as_str() == "bash")
            .context("bash slot missing")?;
        *slot = bash;
        Ok(tools)
    }

    pub fn bind(
        self,
        style: &Style,
        model: &str,
        cwd: &Path,
        home: &Path,
        registry: Vec<Arc<dyn Tool>>,
    ) -> Result<LaunchConfig<OfflineTransport>> {
        let inputs = ComposeInputs {
            default_model: ModelId::new(model)?,
            retry_count: 0,
            chat_url: ChatUrl::default(),
            models_path: "/models",
            gateway: GatewayProvider::new(OfflineTransport, ResolvedCredential::unresolved()),
            secrets: Box::new(NoSecretStore),
            workspace: cwd.into(),
        };
        let cfg = compose_with_tools(style, inputs, |_| registry)?.with_home_override(home.into());
        self.check_tools(&cfg)?;
        Ok(cfg)
    }

    pub fn check_tools(self, cfg: &LaunchConfig<OfflineTransport>) -> Result<()> {
        let expected: &[&str] = match (self.file_tools, self.command) {
            (true, Command::Workspace) => anyhow::bail!("incompatible workspace tool set"),
            (true, _) => &["read", "bash", "edit", "write"],
            (false, Command::Workspace) => &["shell"],
            (false, _) => &["bash"],
        };
        ensure!(
            cfg.tool_registry
                .names()
                .map(|n| n.as_str())
                .eq(expected.iter().copied()),
            "required tools unavailable"
        );
        Ok(())
    }

    pub fn launch(
        self,
        style: &Style,
        shell: Arc<Shell>,
        action: PermissionAction,
    ) -> Result<LaunchConfig<OfflineTransport>> {
        let mut cfg = self.bind(
            style,
            "offline/trial",
            Path::new(ROOT),
            Path::new("/home"),
            self.tools(shell)?,
        )?;
        cfg.run_permission_rules = Some(PermissionRuleSet::new(vec![
            PermissionRule::new("read", "*", PermissionAction::Allow),
            PermissionRule::new("edit", "*", action),
            PermissionRule::new("write", "*", action),
            PermissionRule::new("bash", "*", PermissionAction::Allow),
            PermissionRule::new("shell", "*", PermissionAction::Allow),
            PermissionRule::new("terminal", "*", PermissionAction::Allow),
        ]));
        Ok(cfg)
    }
}
