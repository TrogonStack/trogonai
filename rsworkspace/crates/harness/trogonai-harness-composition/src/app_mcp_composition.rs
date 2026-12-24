//! MCP menu and runtime lifecycle at the application root.
//!
//! Trust mutations live in [`crate::app_mcp_menu_runtime`].

use crate::app_mcp_menu_runtime::McpMenuRuntimeApplication;
use trogonai_harness_mcp::menu_state::Effect;

/// Where an MCP menu completion should repaint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpPresentationOrigin {
    /// The footer owns MCP menu feedback.
    Footer,
    /// The transcript owns a project trust prompt.
    Transcript,
}

/// One completed MCP reload the menu may apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpReloadCompletion {
    /// Whether the reload published a new runtime generation.
    pub published: bool,
}

/// One completed MCP authentication flow the menu may apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpAuthenticationCompletion {
    /// Whether authentication succeeded.
    pub succeeded: bool,
}

/// Application effects for MCP menu lifecycle outside trust mutations.
pub trait McpCompositionApplication: McpMenuRuntimeApplication {
    /// Opens the MCP menu at the current timestamp.
    fn open_mcp_menu(&mut self, now_ms: i64) -> Result<(), Self::Error>;

    /// Closes the MCP menu.
    fn close_mcp_menu(&mut self);

    /// Starts one menu effect such as reload or authentication.
    fn begin_mcp_menu_effect(&mut self, effect: Effect) -> Result<(), Self::Error>;

    /// Records one menu effect failure without aborting the caller.
    fn record_mcp_menu_effect_failure(&mut self, generation: u64, error: Self::Error) -> Result<(), Self::Error>;

    /// Retires live MCP authority after a trust reduction.
    fn begin_mcp_menu_authority_reduction(&mut self, rebuild: bool, generation: u64) -> Result<(), Self::Error>;

    /// Starts authentication for one named server.
    fn start_mcp_authentication(&mut self, server_name: &str) -> Result<(), Self::Error>;

    /// Starts authentication for the menu-selected server.
    fn begin_mcp_menu_authentication(&mut self, generation: u64) -> Result<(), Self::Error>;

    /// Takes one completed authentication result, if any.
    fn take_mcp_authentication_completion(&mut self) -> Result<Option<McpAuthenticationCompletion>, Self::Error>;

    /// Returns where the latest authentication completion should repaint.
    fn mcp_authentication_completion_origin(&self) -> McpPresentationOrigin;

    /// Applies one menu authentication completion.
    fn apply_mcp_menu_authentication_completion(
        &mut self,
        generation: u64,
        completion: &McpAuthenticationCompletion,
    ) -> Result<(), Self::Error>;

    /// Whether authentication is pending for `server_name`.
    fn mcp_authentication_pending(&self, server_name: &str) -> bool;

    /// Takes one completed reload result, if any.
    fn take_mcp_reload_completion(&mut self) -> Result<Option<McpReloadCompletion>, Self::Error>;

    /// Returns where the latest reload completion should repaint.
    fn mcp_reload_completion_origin(&self) -> McpPresentationOrigin;

    /// Applies one menu reload completion.
    fn apply_mcp_menu_reload_completion(
        &mut self,
        generation: u64,
        completion: &McpReloadCompletion,
    ) -> Result<(), Self::Error>;

    /// Writes one project MCP trust prompt into the transcript.
    fn present_project_mcp_prompt(&mut self) -> Result<(), Self::Error>;

    /// Whether a project MCP trust prompt is active.
    fn project_mcp_prompt_active(&self) -> bool;

    /// Returns the active project MCP prompt name.
    fn project_mcp_prompt_name(&self) -> Option<String>;

    /// Suppresses remaining project MCP prompts for this session.
    fn suppress_project_mcp_prompts(&mut self);

    /// Requests a footer repaint.
    fn request_footer_render(&mut self);
}

/// MCP menu composition at the application root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Runtime;

impl Runtime {
    /// Opens the MCP menu.
    pub fn open_mcp_menu<A: McpCompositionApplication>(app: &mut A, now_ms: i64) -> Result<(), A::Error> {
        app.open_mcp_menu(now_ms)
    }

    /// Closes the MCP menu.
    pub fn close_mcp_menu<A: McpCompositionApplication>(app: &mut A) {
        app.close_mcp_menu();
    }

    /// Starts one menu-side effect.
    pub fn begin_mcp_menu_effect<A: McpCompositionApplication>(app: &mut A, effect: Effect) -> Result<(), A::Error> {
        app.begin_mcp_menu_effect(effect)
    }

    /// Records one menu effect failure.
    pub fn record_mcp_menu_effect_failure<A: McpCompositionApplication>(
        app: &mut A,
        generation: u64,
        error: A::Error,
    ) -> Result<(), A::Error> {
        app.record_mcp_menu_effect_failure(generation, error)
    }

    /// Applies one menu reload completion and repaints the footer.
    pub fn apply_mcp_menu_reload_completion<A: McpCompositionApplication>(
        app: &mut A,
        generation: u64,
        completion: &McpReloadCompletion,
    ) -> Result<(), A::Error> {
        app.apply_mcp_menu_reload_completion(generation, completion)?;
        app.request_footer_render();
        Ok(())
    }

    /// Applies one menu authentication completion and repaints the footer.
    pub fn apply_mcp_menu_authentication_completion<A: McpCompositionApplication>(
        app: &mut A,
        generation: u64,
        completion: &McpAuthenticationCompletion,
    ) -> Result<(), A::Error> {
        app.apply_mcp_menu_authentication_completion(generation, completion)?;
        app.request_footer_render();
        Ok(())
    }

    /// Presents one project MCP trust prompt in the transcript.
    pub fn present_project_mcp_prompt<A: McpCompositionApplication>(app: &mut A) -> Result<(), A::Error> {
        app.present_project_mcp_prompt()
    }
}
