//! URL epochs belong only to admitted manual completion responders.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogonai_harness_mcp::call_result::{InputOrigin, InputRequired};
use trogonai_harness_mcp::elicitation::Capabilities;
use trogonai_harness_mcp::runtime::{InputResponder, RuntimeError};
use trogonai_harness_mcp::server_runtime::runtime::McpRuntime;

struct Owner {
    capabilities: Capabilities,
    manual: bool,
}

#[async_trait::async_trait(?Send)]
impl InputResponder for Owner {
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn legacy_url_manual_completion(&self) -> bool {
        self.manual
    }

    async fn respond(&self, _origin: &InputOrigin<'_>, _required: &InputRequired) -> Result<String, RuntimeError> {
        panic!("binding ownership cannot ask or open a URL")
    }
}

fn interactive() -> Owner {
    Owner {
        capabilities: Capabilities { form: true, url: true },
        manual: true,
    }
}

#[test]
fn missing_and_noninteractive_owners_receive_no_url_epoch() {
    let mut runtime = McpRuntime::new(interactive().capabilities);
    assert_eq!(runtime.bind_manual_url_owner(None), None);
    let headless = Owner {
        capabilities: Capabilities::default(),
        manual: true,
    };
    assert_eq!(runtime.bind_manual_url_owner(Some(&headless)), None);
    let remote_only = Owner {
        manual: false,
        ..interactive()
    };
    assert_eq!(runtime.bind_manual_url_owner(Some(&remote_only)), None);
    assert_eq!(runtime.legacy_url_generation(), None);
}

#[test]
fn form_only_runtime_or_owner_cannot_receive_a_url_epoch() {
    let form = Owner {
        capabilities: Capabilities { form: true, url: false },
        manual: true,
    };
    let mut runtime = McpRuntime::new(form.capabilities);
    assert_eq!(runtime.bind_manual_url_owner(Some(&interactive())), None);
    let mut runtime = McpRuntime::new(interactive().capabilities);
    assert_eq!(runtime.bind_manual_url_owner(Some(&form)), None);
    assert_eq!(runtime.legacy_url_generation(), None);
}

#[test]
fn retired_runtimes_refuse_url_ownership_even_after_an_epoch_was_allocated() {
    let mut runtime = McpRuntime::new(interactive().capabilities);
    let epoch = runtime.bind_manual_url_owner(Some(&interactive()));
    assert!(epoch.is_some());
    let waiters = trogonai_harness_mcp::legacy_url_registry::Waiters::new();
    let tracer = trogonai_harness_host::Tracer::disabled();
    let _ = runtime.retire(&waiters, &tracer);
    assert_eq!(runtime.bind_manual_url_owner(Some(&interactive())), None);
    assert_eq!(runtime.legacy_url_generation(), epoch);
}

#[test]
fn actual_interactive_owners_use_distinct_stable_url_epochs() {
    let mut first = McpRuntime::new(interactive().capabilities);
    let mut second = McpRuntime::new(interactive().capabilities);
    let first_epoch = first.bind_manual_url_owner(Some(&interactive())).unwrap();
    let second_epoch = second.bind_manual_url_owner(Some(&interactive())).unwrap();
    assert_eq!(first.legacy_url_generation(), Some(first_epoch));
    assert_ne!(first_epoch, second_epoch);
    assert_eq!(first.bind_manual_url_owner(Some(&interactive())), Some(first_epoch));
}
