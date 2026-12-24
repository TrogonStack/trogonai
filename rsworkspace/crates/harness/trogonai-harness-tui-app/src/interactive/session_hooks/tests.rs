//! Tests for session hooks.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    HandlerError, HandlerName, Hook, SessionEndHandler, SessionEndInput, SessionStartHandler, SessionStartInput,
};
use trogonai_harness_host::Tracer;
use trogonai_harness_tooling::hooks::HookRuntime;

use super::*;

struct Recording {
    name: HandlerName,
    seen: Mutex<Vec<String>>,
}

impl Recording {
    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    fn note(&self, line: String) {
        self.seen.lock().unwrap().push(line);
    }
}

impl Hook for Recording {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl SessionStartHandler for Recording {
    async fn run(&self, input: SessionStartInput) -> Result<(), HandlerError> {
        let scope = &input.invocation.scope;
        self.note(format!(
            "start {} resumable={} {}",
            scope.session().map_or("-", SessionId::as_str),
            input.resumable,
            scope.kind().label()
        ));
        Ok(())
    }
}

#[async_trait]
impl SessionEndHandler for Recording {
    async fn run(&self, input: SessionEndInput) -> Result<(), HandlerError> {
        self.note(format!(
            "end {}",
            input.invocation.scope.session().map_or("-", SessionId::as_str)
        ));
        Ok(())
    }
}

fn hooked() -> (Arc<Recording>, HookRuntimeView) {
    let recording = Arc::new(Recording {
        name: HandlerName::new("recording").unwrap(),
        seen: Mutex::default(),
    });
    let mut runtime = HookRuntime::new(Arc::new(Tracer::disabled()));
    runtime
        .register_session_start(Arc::clone(&recording) as Arc<dyn SessionStartHandler>)
        .unwrap();
    runtime
        .register_session_end(Arc::clone(&recording) as Arc<dyn SessionEndHandler>)
        .unwrap();
    (recording, runtime.freeze())
}

fn live(id: &str, saved: bool) -> Option<(SessionId, bool)> {
    Some((SessionId::new(id).unwrap(), saved))
}

#[test]
fn each_change_in_the_live_session_is_told_once() {
    let (recording, view) = hooked();
    let hooks = SessionHooks::default();
    let scope = Scope::interactive("/workspace");

    hooks.sync(&view, &scope, live("fresh", false));
    hooks.sync(&view, &scope, live("fresh", false));
    // The first prompt puts the session on disk.
    hooks.sync(&view, &scope, live("fresh", true));
    // `/resume` swaps in another session.
    hooks.sync(&view, &scope, live("resumed", true));
    hooks.end(&view, &scope);
    hooks.end(&view, &scope);

    assert_eq!(
        recording.seen(),
        [
            "start fresh resumable=false interactive",
            "start fresh resumable=true interactive",
            "end fresh",
            "start resumed resumable=true interactive",
            "end resumed",
        ]
    );
}

#[test]
fn an_ended_session_is_not_ended_again_when_its_successor_arrives() {
    let (recording, view) = hooked();
    let hooks = SessionHooks::default();
    let scope = Scope::interactive("/workspace");

    hooks.sync(&view, &scope, live("old", true));
    // A transition ends the session before its successor is live.
    hooks.end(&view, &scope);
    hooks.sync(&view, &scope, live("new", false));

    assert_eq!(
        recording.seen(),
        [
            "start old resumable=true interactive",
            "end old",
            "start new resumable=false interactive",
        ]
    );
}

/// `/fork` and `/new` end the live session from inside the app's own
/// `block_on`, and a frame flushed while a prompt runs can start one
/// there; `futures_executor` refuses to be entered twice on one thread.
#[test]
fn hooks_are_told_from_inside_the_apps_own_executor() {
    let (recording, view) = hooked();
    let hooks = SessionHooks::default();
    let scope = Scope::interactive("/workspace");

    futures_executor::block_on(async {
        hooks.sync(&view, &scope, live("old", true));
        hooks.end(&view, &scope);
        hooks.sync(&view, &scope, live("forked", false));
    });

    assert_eq!(
        recording.seen(),
        [
            "start old resumable=true interactive",
            "end old",
            "start forked resumable=false interactive",
        ]
    );
}

#[test]
fn no_live_session_tells_hooks_nothing() {
    let (recording, view) = hooked();
    let hooks = SessionHooks::default();
    let scope = Scope::interactive("/workspace");
    hooks.sync(&view, &scope, None);
    hooks.end(&view, &scope);
    assert!(recording.seen().is_empty());
}

#[test]
fn what_happens_in_the_live_session_names_it_and_nothing_else_does() {
    let hooks = SessionHooks::default();
    let base = Scope::interactive("/workspace");
    assert_eq!(hooks.scope(&base).session(), None);
    let id = SessionId::new("session-7").unwrap();
    hooks.sync(&HookRuntimeView::empty(), &base, Some((id.clone(), false)));
    assert_eq!(hooks.scope(&base).session(), Some(&id));
    hooks.end(&HookRuntimeView::empty(), &base);
    assert_eq!(hooks.scope(&base).session(), None);
}
