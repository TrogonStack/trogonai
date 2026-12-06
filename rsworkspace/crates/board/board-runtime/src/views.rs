use crate::{
    InvalidRequest, Store,
    access::{AccessError, Caller},
};
use anyhow::{Result, ensure};
use async_nats::jetstream::kv;
use board_domain::board::Permission;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ViewSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<serde_json::Value>,
    pub name: String,
    pub query: String,
    pub layout: String,
    pub filter: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox: Option<Inbox>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Inbox {
    All,
    Assigned,
    Created,
    Mentioned,
    Subscribed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedView {
    #[serde(default)]
    created_revision: u64,
    #[serde(skip)]
    pub pinned: bool,
    pub id: String,
    pub scope: String,
    pub revision: u64,
    pub spec: ViewSpec,
}

impl SavedView {
    fn incarnation(&self) -> u64 {
        if self.created_revision == 0 {
            self.revision
        } else {
            self.created_revision
        }
    }
    fn pin_key(&self) -> String {
        format!("{}/{}", self.scope, self.id)
    }
    fn with_pin(mut self, pins: &BTreeMap<String, u64>) -> Self {
        self.pinned = pins.get(&self.pin_key()) == Some(&self.incarnation());
        self
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    #[error("view changed; reload its current revision")]
    Conflict,
    #[error("view does not exist")]
    Missing,
}

#[derive(Default, Serialize, Deserialize)]
struct Catalog {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pins: BTreeMap<String, u64>,
    sequence: u64,
    views: BTreeMap<String, SavedView>,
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

    async fn view_catalog(&self, key: &str) -> Result<(u64, Catalog)> {
        match self.views.entry(key).await? {
            Some(entry) => Ok((entry.revision, serde_json::from_slice(&entry.value)?)),
            None => Ok((0, Catalog::default())),
        }
    }

    pub async fn list_views(&self, board: &str, caller: &Caller) -> Result<Vec<SavedView>> {
        let key = self.view_key(board, caller, "personal", false).await?;
        let personal = self.view_catalog(&key).await?.1;
        let mut views = Vec::new();
        if !board.is_empty() {
            let shared = self.view_key(board, caller, "shared", false).await?;
            views.extend(self.view_catalog(&shared).await?.1.views.into_values());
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
        let shared = self.view_key(board, caller, "shared", false).await?;
        for _ in 0..8 {
            let (head, mut personal) = self.view_catalog(&key).await?;
            let shared = self.view_catalog(&shared).await?.1;
            let views = match scope {
                "personal" => &personal.views,
                "shared" => &shared.views,
                _ => return Err(InvalidRequest("view scope must be personal or shared").into()),
            };
            let view = views.get(id).ok_or(ViewError::Missing)?.clone();
            ensure!(view.revision == expected, ViewError::Conflict);
            let target = view.pin_key();
            let incarnation = view.incarnation();
            let live = shared
                .views
                .values()
                .chain(personal.views.values())
                .map(|v| (v.pin_key(), v.incarnation()))
                .collect::<BTreeMap<_, _>>();
            personal
                .pins
                .retain(|coordinate, generation| live.get(coordinate) == Some(generation));
            if pinned {
                personal.pins.insert(target, incarnation);
            } else {
                personal.pins.remove(&target);
            }
            match self
                .views
                .update(&key, serde_json::to_vec(&personal)?.into(), head)
                .await
            {
                Ok(_) => return Ok(view.with_pin(&personal.pins)),
                Err(e) if e.kind() == kv::UpdateErrorKind::WrongLastRevision => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(ViewError::Conflict.into())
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
        for _ in 0..8 {
            let (head, mut catalog) = self.view_catalog(&key).await?;
            let source = catalog.views.get(source).ok_or(ViewError::Missing)?;
            ensure!(
                source.revision == expected && !catalog.views.contains_key(id),
                ViewError::Conflict
            );
            ensure!(catalog.views.len() < 64, InvalidRequest("view limit reached"));
            catalog.sequence = catalog.sequence.checked_add(1).ok_or(ViewError::Conflict)?;
            let copy_name = if name.is_empty() {
                let mut title = String::from("Copy of ");
                for c in source.spec.name.chars() {
                    if title.len() + c.len_utf8() > 160 {
                        break;
                    }
                    title.push(c);
                }
                title
            } else {
                name.clone()
            };
            let view = SavedView {
                id: id.into(),
                scope: "personal".into(),
                created_revision: catalog.sequence,
                revision: catalog.sequence,
                pinned: false,
                spec: ViewSpec {
                    name: copy_name,
                    ..source.spec.clone()
                },
            };
            catalog.views.insert(id.into(), view.clone());
            match self
                .views
                .update(&key, serde_json::to_vec(&catalog)?.into(), head)
                .await
            {
                Ok(_) => return Ok(view),
                Err(e) if e.kind() == kv::UpdateErrorKind::WrongLastRevision => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(ViewError::Conflict.into())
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
            Some(self.view_catalog(&personal).await?.1.pins)
        } else {
            None
        };
        for _ in 0..8 {
            let (head, mut catalog) = self.view_catalog(&key).await?;
            let current = catalog.views.get(id);
            ensure!(spec.is_some() || current.is_some(), ViewError::Missing);
            ensure!(current.map_or(0, |view| view.revision) == expected, ViewError::Conflict);
            catalog.sequence = catalog.sequence.checked_add(1).ok_or(ViewError::Conflict)?;
            let next = spec.as_ref().map(|spec| SavedView {
                created_revision: current.map_or(catalog.sequence, SavedView::incarnation),
                pinned: false,
                id: id.into(),
                scope: scope.into(),
                revision: catalog.sequence,
                spec: ViewSpec {
                    description: spec
                        .description
                        .clone()
                        .or_else(|| current.and_then(|v| v.spec.description.clone())),
                    icon: spec.icon.clone().or_else(|| current.and_then(|v| v.spec.icon.clone())),
                    presentation: spec
                        .presentation
                        .clone()
                        .or_else(|| current.and_then(|view| view.spec.presentation.clone())),
                    ..spec.clone()
                },
            });
            if let Some(v) = &next {
                ensure!(
                    current.is_some() || catalog.views.len() < 64,
                    InvalidRequest("view limit reached")
                );
                catalog.views.insert(id.to_string(), v.clone());
            } else {
                catalog.views.remove(id);
            }
            match self
                .views
                .update(&key, serde_json::to_vec(&catalog)?.into(), head)
                .await
            {
                Ok(_) => {
                    return Ok(next.map(|view| view.with_pin(shared_reader_pins.as_ref().unwrap_or(&catalog.pins))));
                }
                Err(e) if e.kind() == kv::UpdateErrorKind::WrongLastRevision => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(ViewError::Conflict.into())
    }
}
