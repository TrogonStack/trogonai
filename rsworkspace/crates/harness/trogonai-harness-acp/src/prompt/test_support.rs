//! Shared test-only fixtures for `prompt`'s own module tests.
//!
//! `gather_error` has no counterpart here: the port's
//! [`trogonai_harness_agent::context_contract::ContextProvider::gather_project_context`] is
//! infallible by design (see `prompt/project_context.rs`'s own doc comment),
//! so there is nothing for a fixture to fail with.
//!
//! `createSymlinkOrSkip` has no counterpart either. It exists in the
//! reference to make an OS-level symlink and skip the test when the platform
//! or its permissions refuse one; the port's tests that need a symlink use
//! [`trogonai_harness_host::memory::MemoryFileSystem::with_link`] instead, an in-memory
//! link that never fails and so never needs a skip path.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_agent::context_contract::{
    ContextProvider, InitialContextInput, ProviderContext, Registry, StaticContextInput, TransientContextInput,
};
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_tooling::DevboxProvider;
use trogonai_harness_tooling::devbox::{DevboxControl, DevboxError, DevboxOutcome};
use trogonai_harness_types::Message;

use crate::prompt::context::{AcpContext, CapturedTurnPolicy};
use crate::prompt_seam::PromptRequest;

/// What one call to [`AcpContextRegistryFixture`] recorded, gathered behind a
/// lock because [`ContextProvider`] requires `Send + Sync` and the fixture's
/// methods take `&self`: the same interior-mutability shape `fixture::Collected`
/// already uses for its own `Send + Sync`-bounded frame sink. The runtime that
/// drives these tests is single-threaded; the lock exists to satisfy the trait
/// bound, not because two threads ever actually contend for it.
#[derive(Debug, Default)]
struct FixtureCalls {
    gather_calls: usize,
    static_context: Option<String>,
    transient_calls: usize,
    transient_permission_mode: Option<PermissionMode>,
}

/// A [`ContextProvider`] that counts every call it is given, so a test can
/// assert the registry seam was reached and with what.
#[derive(Debug, Default)]
pub(crate) struct AcpContextRegistryFixture {
    calls: Mutex<FixtureCalls>,
}

impl AcpContextRegistryFixture {
    /// A fixture that has recorded nothing yet.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// How many times [`ContextProvider::gather_project_context`] was called.
    pub(crate) fn gather_calls(&self) -> usize {
        self.calls.lock().expect("fixture calls not poisoned").gather_calls
    }

    /// The project context [`ContextProvider::append_static`] was last given.
    pub(crate) fn static_context(&self) -> Option<String> {
        self.calls
            .lock()
            .expect("fixture calls not poisoned")
            .static_context
            .clone()
    }

    /// How many times [`ContextProvider::append_transient`] was called.
    pub(crate) fn transient_calls(&self) -> usize {
        self.calls.lock().expect("fixture calls not poisoned").transient_calls
    }

    /// The permission mode [`ContextProvider::append_transient`] was last given.
    pub(crate) fn transient_permission_mode(&self) -> Option<PermissionMode> {
        self.calls
            .lock()
            .expect("fixture calls not poisoned")
            .transient_permission_mode
    }
}

#[async_trait]
impl ContextProvider for AcpContextRegistryFixture {
    fn id(&self) -> &str {
        "test.acp_context"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        let mut calls = self.calls.lock().expect("fixture calls not poisoned");
        calls.gather_calls += 1;
        ProviderContext {
            content: Some(format!("ACP registry context {}", calls.gather_calls)),
            ..ProviderContext::default()
        }
    }

    fn append_static(&self, input: &StaticContextInput<'_>, messages: &mut Vec<Message>) {
        self.calls.lock().expect("fixture calls not poisoned").static_context = Some(input.project_context.to_owned());
        messages.push(Message::system(input.project_context.to_owned()));
    }

    async fn append_transient(&self, input: &TransientContextInput<'_>, messages: &mut Vec<Message>) {
        let mut calls = self.calls.lock().expect("fixture calls not poisoned");
        calls.transient_calls += 1;
        calls.transient_permission_mode = Some(input.permission_mode);
        messages.push(Message::system("ACP registry transient"));
    }
}

/// A [`Registry`] over one fresh [`AcpContextRegistryFixture`], for a test
/// that wants to drive the registry seam and then read what it recorded.
pub(crate) fn test_acp_context_registry() -> (Registry, Arc<AcpContextRegistryFixture>) {
    let fixture = Arc::new(AcpContextRegistryFixture::new());
    (Registry::new(Arc::clone(&fixture) as Arc<dyn ContextProvider>), fixture)
}

/// A [`DevboxProvider`] that reports no sandbox is there, unconditionally.
#[derive(Debug, Default)]
pub(crate) struct UnavailableDevboxForTest;

#[async_trait]
impl DevboxProvider for UnavailableDevboxForTest {
    async fn execute(
        &self,
        _command: &str,
        _cwd: &str,
        _control: &DevboxControl,
    ) -> Result<DevboxOutcome, DevboxError> {
        Ok(DevboxOutcome::NotThere)
    }
}

/// An [`AcpContext`] over a fresh session, with `registry` in place of the
/// fixture's usual silent one.
pub(crate) fn init_test_acp_state(
    registry: Registry,
    permission_mode: PermissionMode,
) -> AcpContext<trogonai_harness_host::memory::OfflineTransport> {
    let mut cfg = crate::fixture::launch_config();
    cfg.context_registry = registry;
    cfg.devbox_provider = Some(Box::new(UnavailableDevboxForTest));
    let mut state = crate::server::ServerState::new(
        cfg,
        Box::new(crate::fixture::Collected::default()),
        crate::fixture::server_host(),
    );
    state.active_session = Some(crate::fixture::active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    AcpContext::new(
        handles,
        CapturedTurnPolicy::captured_from(&PromptRequest {
            input: Default::default(),
            id: None,
            params: None,
            mode: trogonai_harness_types::ModeId::new("inspect").expect("valid mode id"),
            permission_mode,
        }),
    )
}

#[cfg(test)]
mod tests;

/// Reads `request`'s params into its input the way `startPrompt` does, for a
/// test that hands the request to a handler directly.
pub(crate) fn read_input<Transport>(
    handles: &crate::prompt_seam::PromptHandles<Transport>,
    mut request: PromptRequest,
) -> PromptRequest {
    let version = handles.connection.borrow().protocol_version;
    request.input = futures_executor::block_on(async {
        let mut input = crate::prompt::image_capture::read_prompt_input(handles, version, request.params.as_ref())
            .await
            .expect("the prompt is read");
        crate::prompt::image_capture::capture_prompt_images(handles, &mut input)
            .await
            .expect("the prompt's images are captured");
        input
    });
    request
}
