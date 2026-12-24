use std::sync::Mutex;

use super::{
    DiagnosticsReport, DiagnosticsRequest, DiagnosticsView, FileChange, LanguageServices, Navigation,
    NavigationRequest, Query, Unavailable,
};
use async_trait::async_trait;

/// Language services that answer from a script, for tests of the code
/// that consumes the capability.
///
/// Each diagnostics request takes the next scripted report, or an empty one
/// when the script has run out; every change and request is recorded.
#[derive(Debug, Default)]
pub struct ScriptedLanguageServices {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    reports: Vec<DiagnosticsReport>,
    changes: Vec<FileChange>,
    requests: Vec<(Vec<std::path::PathBuf>, DiagnosticsView)>,
    navigations: Vec<Navigation>,
    queries: Vec<Query>,
    shut_down: bool,
}

impl ScriptedLanguageServices {
    /// Services with nothing scripted.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The same services, answering the next request with `report`.
    #[must_use]
    pub fn answering(self, report: DiagnosticsReport) -> Self {
        crate::lock(&self.state).reports.push(report);
        self
    }

    /// The same services, answering the next navigation request with
    /// `navigation`. Without one scripted, a request is answered
    /// [`Unavailable::NoServer`].
    #[must_use]
    pub fn navigating(self, navigation: Navigation) -> Self {
        crate::lock(&self.state).navigations.push(navigation);
        self
    }

    /// Every navigation query, in order.
    #[must_use]
    pub fn queries(&self) -> Vec<Query> {
        crate::lock(&self.state).queries.clone()
    }

    /// Every change the services were told about, in order.
    #[must_use]
    pub fn changes(&self) -> Vec<FileChange> {
        crate::lock(&self.state).changes.clone()
    }

    /// Every request's paths and view, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<(Vec<std::path::PathBuf>, DiagnosticsView)> {
        crate::lock(&self.state).requests.clone()
    }

    /// Whether the services were shut down.
    #[must_use]
    pub fn shut_down(&self) -> bool {
        crate::lock(&self.state).shut_down
    }
}

#[async_trait(?Send)]
impl LanguageServices for ScriptedLanguageServices {
    async fn changed(&self, change: FileChange) {
        crate::lock(&self.state).changes.push(change);
    }

    async fn diagnostics(&self, request: DiagnosticsRequest<'_>) -> DiagnosticsReport {
        let mut state = crate::lock(&self.state);
        state.requests.push((request.paths.to_vec(), request.view));
        if state.reports.is_empty() {
            DiagnosticsReport::default()
        } else {
            state.reports.remove(0)
        }
    }

    async fn navigate(&self, request: NavigationRequest<'_>) -> Navigation {
        let mut state = crate::lock(&self.state);
        state.queries.push(request.query.clone());
        if state.navigations.is_empty() {
            Navigation::Unavailable(Unavailable::NoServer)
        } else {
            state.navigations.remove(0)
        }
    }

    async fn shutdown(&self) {
        crate::lock(&self.state).shut_down = true;
    }
}
