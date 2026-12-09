pub use board_domain::view_catalog::{Inbox, SavedView, ViewSpec};

use crate::{
    InvalidRequest, Store,
    access::{AccessError, Caller},
    constants::LEGACY_VIEWS_BUCKET,
    legacy_bucket,
};
use anyhow::{Result, ensure};
use board_domain::{
    board::Permission,
    view_catalog::{
        DuplicateView, ImportViewCatalog, PinTarget, PinView, RemoveView, SaveView, ViewCatalog, ViewCatalogError,
        ViewCatalogState,
    },
};
use sha2::{Digest, Sha256};
use trogon_decider::Decider;
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};
use trogonai_proto::board::views::v1;

#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    #[error("view changed; reload its current revision")]
    Conflict,
    #[error("view does not exist")]
    Missing,
}

/// Maps a catalog rejection onto the errors callers already handle.
fn view_error(error: ViewCatalogError) -> anyhow::Error {
    match error {
        ViewCatalogError::Conflict => ViewError::Conflict.into(),
        ViewCatalogError::Missing => ViewError::Missing.into(),
        ViewCatalogError::LimitReached => InvalidRequest("view limit reached").into(),
        error => error.into(),
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 160
}

impl Store {
    async fn view_key(&self, board: &str, caller: &Caller, scope: &str, write: bool) -> Result<String> {
        if board.is_empty() {
            ensure!(scope == "personal", InvalidRequest("dashboard views are personal"));
            ensure!(
                caller.access.delegated_cap.is_none() && caller.access.role_cap.contains(&Permission::Read),
                AccessError::Denied
            );
            let owner = serde_json::to_vec(&(&caller.access.principal, &caller.profile))?;
            return Ok(format!("dashboard.personal.{}", hex::encode(Sha256::digest(owner))));
        }
        let state = self.board_state(board).await?;
        let board_permissions = state.resolve_board(&caller.access).permissions;
        let can_read = board_permissions.contains(&Permission::Read)
            || state
                .channels()
                .iter()
                .any(|c| state.resolve(&caller.access, c).permissions.contains(&Permission::Read));
        ensure!(state.name().is_some() && can_read, AccessError::Denied);
        match scope {
            "personal" => {
                let owner = serde_json::to_vec(&(&caller.access.principal, &caller.profile))?;
                Ok(format!("{board}.personal.{}", hex::encode(Sha256::digest(owner))))
            }
            "shared" => {
                ensure!(
                    !write || board_permissions.contains(&Permission::Manage),
                    AccessError::Denied
                );
                Ok(format!("{board}.shared"))
            }
            _ => Err(InvalidRequest("view scope must be personal or shared").into()),
        }
    }

    /// Runs one command on a single view catalog stream. Domain rejections come back in the inner result.
    async fn run_view<C>(&self, command: &C) -> Result<Result<ViewCatalogState, ViewCatalogError>>
    where
        C: Decider<
                StreamId = str,
                State = ViewCatalogState,
                Event = v1::ViewCatalogEvent,
                DecideError = ViewCatalogError,
            > + Sync,
    {
        let store = self.views.store()?;
        let result = Box::pin(
            CommandExecution::new(&store, command)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute(),
        )
        .await;
        match result {
            Ok(out) => Ok(Ok(out.state)),
            Err(CommandError::Decide(error) | CommandError::Evolve(error)) => Ok(Err(error)),
            Err(error) => Err(error.into()),
        }
    }

    /// Rebuilds one view catalog, importing its legacy stored catalog once when the stream is empty.
    async fn view_catalog(&self, key: &str) -> Result<ViewCatalog> {
        let state = self.views.state::<ViewCatalogState, v1::ViewCatalogEvent>(key).await?;
        if state.initialized() {
            return Ok(state.catalog().clone());
        }
        let Some(kv) = legacy_bucket::open(self.views.js(), LEGACY_VIEWS_BUCKET).await? else {
            return Ok(state.catalog().clone());
        };
        let Some(bytes) = kv.get(key).await? else {
            return Ok(state.catalog().clone());
        };
        let command = ImportViewCatalog {
            catalog: key.to_owned(),
            legacy: serde_json::from_slice(&bytes)?,
        };
        match self.run_view(&command).await? {
            Ok(state) => Ok(state.catalog().clone()),
            // A concurrent import or change already wrote the stream.
            Err(ViewCatalogError::AlreadyImported) => Ok(self
                .views
                .state::<ViewCatalogState, v1::ViewCatalogEvent>(key)
                .await?
                .catalog()
                .clone()),
            Err(error) => Err(view_error(error)),
        }
    }

    pub async fn list_views(&self, board: &str, caller: &Caller) -> Result<Vec<SavedView>> {
        let key = self.view_key(board, caller, "personal", false).await?;
        let personal = self.view_catalog(&key).await?;
        let mut views = Vec::new();
        if !board.is_empty() {
            let shared = self.view_key(board, caller, "shared", false).await?;
            views.extend(self.view_catalog(&shared).await?.views.into_values());
        }
        views.extend(personal.views.into_values());
        Ok(views.into_iter().map(|view| view.with_pin(&personal.pins)).collect())
    }

    pub async fn set_view_pin(
        &self,
        board: &str,
        caller: &Caller,
        scope: &str,
        id: &str,
        expected: u64,
        pinned: bool,
    ) -> Result<SavedView> {
        ensure!(!board.is_empty(), InvalidRequest("pinning requires a repository view"));
        let key = self.view_key(board, caller, "personal", false).await?;
        let shared_key = self.view_key(board, caller, "shared", false).await?;
        let personal = self.view_catalog(&key).await?;
        // Pins live in the reader's personal catalog; the shared catalog is only read.
        let shared = self.view_catalog(&shared_key).await?;
        let (view, target) = match scope {
            "personal" => {
                let view = personal.views.get(id).ok_or(ViewError::Missing)?.clone();
                let target = PinTarget::Own {
                    id: id.to_owned(),
                    expected,
                };
                (view, target)
            }
            "shared" => {
                let view = shared.views.get(id).ok_or(ViewError::Missing)?.clone();
                ensure!(view.revision == expected, ViewError::Conflict);
                let target = PinTarget::Other {
                    coordinate: view.pin_key(),
                    incarnation: view.incarnation(),
                };
                (view, target)
            }
            _ => return Err(InvalidRequest("view scope must be personal or shared").into()),
        };
        let command = PinView {
            catalog: key,
            target,
            pinned,
            others: shared
                .views
                .values()
                .map(|view| (view.pin_key(), view.incarnation()))
                .collect(),
        };
        let pins = match self.run_view(&command).await? {
            Ok(state) => state.catalog().pins.clone(),
            Err(ViewCatalogError::Unchanged) => self.view_catalog(&command.catalog).await?.pins,
            Err(error) => return Err(view_error(error)),
        };
        Ok(view.with_pin(&pins))
    }

    pub async fn duplicate_dashboard_view(
        &self,
        caller: &Caller,
        source: &str,
        expected: u64,
        id: &str,
        name: String,
    ) -> Result<SavedView> {
        ensure!(
            valid_id(source) && valid_id(id) && (name.is_empty() || valid_name(&name)),
            InvalidRequest("invalid view ID or name")
        );
        let key = self.view_key("", caller, "personal", true).await?;
        self.view_catalog(&key).await?;
        let command = DuplicateView {
            catalog: key,
            source: source.to_owned(),
            expected,
            id: id.to_owned(),
            name,
        };
        let state = self.run_view(&command).await?.map_err(view_error)?;
        Ok(state.catalog().views.get(id).ok_or(ViewError::Missing)?.clone())
    }

    pub async fn change_view(
        &self,
        board: &str,
        caller: &Caller,
        scope: &str,
        id: &str,
        expected: u64,
        spec: Option<ViewSpec>,
    ) -> Result<Option<SavedView>> {
        ensure!(valid_id(id), InvalidRequest("invalid view ID"));
        if let Some(s) = &spec {
            ensure!(
                (s.description.is_none() && s.icon.is_none()) || board.is_empty(),
                InvalidRequest("description and icon require a dashboard view")
            );
            ensure!(
                s.description.as_ref().is_none_or(|v| v.chars().count() <= 512)
                    && s.icon
                        .as_ref()
                        .is_none_or(|v| v.chars().count() <= 16 && !v.chars().any(char::is_control)),
                InvalidRequest("invalid dashboard description or icon")
            );
            ensure!(
                s.presentation.is_none() || !board.is_empty(),
                InvalidRequest("repository presentation requires a board")
            );
            ensure!(
                serde_json::to_vec(&s.presentation)?.len() <= 2048,
                InvalidRequest("repository presentation is too large")
            );
            ensure!(
                s.inbox.is_none() || board.is_empty(),
                InvalidRequest("inbox filter requires a dashboard view")
            );
            ensure!(
                valid_name(&s.name)
                    && s.query.len() <= 2048
                    && matches!(s.layout.as_str(), "list" | "board")
                    && serde_json::to_vec(&s.filter)?.len() <= 8192,
                InvalidRequest("invalid view name, layout or filter")
            );
        }
        let key = self.view_key(board, caller, scope, true).await?;
        let shared_reader_pins = if scope == "shared" && spec.is_some() {
            let personal = self.view_key(board, caller, "personal", false).await?;
            Some(self.view_catalog(&personal).await?.pins)
        } else {
            None
        };
        self.view_catalog(&key).await?;
        let Some(spec) = spec else {
            let command = RemoveView {
                catalog: key,
                id: id.to_owned(),
                expected,
            };
            self.run_view(&command).await?.map_err(view_error)?;
            return Ok(None);
        };
        let command = SaveView {
            catalog: key,
            id: id.to_owned(),
            scope: scope.to_owned(),
            expected,
            spec,
        };
        let state = self.run_view(&command).await?.map_err(view_error)?;
        let catalog = state.catalog();
        let view = catalog.views.get(id).ok_or(ViewError::Missing)?.clone();
        Ok(Some(
            view.with_pin(shared_reader_pins.as_ref().unwrap_or(&catalog.pins)),
        ))
    }
}
