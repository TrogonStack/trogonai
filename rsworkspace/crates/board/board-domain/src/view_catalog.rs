//! Saved issue view catalog aggregate: one event stream per personal or shared catalog.
//!
//! Every change advances the catalog sequence, which doubles as the revision callers name for
//! optimistic edits. The stream's expected version serializes racing edits to one catalog.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::convert::Infallible;
use trogon_decider::{Decider, Decision, Evolve, StateSnapshot, WritePrecondition};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_proto::board::views::{ViewCatalogEventCase, ViewCatalogStateSnapshotPayloadError, state_v1, v1};

/// Most views one catalog holds.
pub const VIEW_LIMIT: usize = 64;
const NAME_LIMIT: usize = 160;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ViewCatalogError {
    #[error("view changed; reload its current revision")]
    Conflict,
    #[error("view does not exist")]
    Missing,
    #[error("view limit reached")]
    LimitReached,
    /// The change leaves the catalog as it is. Callers treat this as a successful no-op.
    #[error("view catalog unchanged")]
    Unchanged,
    /// The stream already has history, so a legacy catalog is never imported over it.
    #[error("view catalog history already exists")]
    AlreadyImported,
    #[error("invalid {0}")]
    Invalid(&'static str),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    /// Catalog sequence that created this incarnation, so a pin never follows a recreated view.
    pub fn incarnation(&self) -> u64 {
        if self.created_revision == 0 {
            self.revision
        } else {
            self.created_revision
        }
    }

    /// The pin coordinate `scope/id`.
    pub fn pin_key(&self) -> String {
        format!("{}/{}", self.scope, self.id)
    }

    #[must_use]
    pub fn with_pin(mut self, pins: &BTreeMap<String, u64>) -> Self {
        self.pinned = pins.get(&self.pin_key()) == Some(&self.incarnation());
        self
    }
}

/// A complete catalog. Its JSON shape matches the legacy stored record.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ViewCatalog {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pins: BTreeMap<String, u64>,
    pub sequence: u64,
    pub views: BTreeMap<String, SavedView>,
}

/// Current catalog rebuilt from one catalog's event stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewCatalogState {
    catalog: ViewCatalog,
    initialized: bool,
}

impl ViewCatalogState {
    pub fn catalog(&self) -> &ViewCatalog {
        &self.catalog
    }

    /// True once the catalog stream recorded any event.
    pub fn initialized(&self) -> bool {
        self.initialized
    }

    fn next_sequence(&self) -> Result<u64, ViewCatalogError> {
        self.catalog.sequence.checked_add(1).ok_or(ViewCatalogError::Conflict)
    }
}

impl Evolve<v1::ViewCatalogEvent> for ViewCatalogState {
    type Error = ViewCatalogError;

    fn evolve(mut self, event: &v1::ViewCatalogEvent) -> Result<Self, Self::Error> {
        let catalog = &mut self.catalog;
        match event.event.as_ref().ok_or(ViewCatalogError::Invalid("view event"))? {
            ViewCatalogEventCase::Saved(saved) => {
                let view = view_from_proto(saved.saved_view.as_option().ok_or(ViewCatalogError::Invalid("view"))?)?;
                catalog.sequence = view.revision;
                catalog.views.insert(view.id.clone(), view);
            }
            ViewCatalogEventCase::Removed(removed) => {
                catalog.views.remove(&removed.id).ok_or(ViewCatalogError::Missing)?;
                catalog.sequence = removed.revision;
            }
            ViewCatalogEventCase::PinsReplaced(replaced) => {
                catalog.pins = pins_from_proto(&replaced.pins);
            }
            ViewCatalogEventCase::Imported(imported) => {
                if self.initialized {
                    return Err(ViewCatalogError::AlreadyImported);
                }
                *catalog = catalog_from_proto(
                    imported
                        .catalog
                        .as_option()
                        .ok_or(ViewCatalogError::Invalid("view catalog"))?,
                )?;
            }
        }
        self.initialized = true;
        Ok(self)
    }
}

/// Creates or replaces the view `id`. `expected` is its current revision, or zero to create it.
/// A replacement keeps the description, icon and presentation it does not override.
#[derive(Clone, Debug)]
pub struct SaveView {
    pub catalog: String,
    pub id: String,
    pub scope: String,
    pub expected: u64,
    pub spec: ViewSpec,
}

impl Decider for SaveView {
    type StreamId = str;
    type State = ViewCatalogState;
    type Event = v1::ViewCatalogEvent;
    type DecideError = ViewCatalogError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.catalog
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let current = state.catalog.views.get(&command.id);
        if current.map_or(0, |view| view.revision) != command.expected {
            return Err(ViewCatalogError::Conflict);
        }
        let revision = state.next_sequence()?;
        if current.is_none() && state.catalog.views.len() >= VIEW_LIMIT {
            return Err(ViewCatalogError::LimitReached);
        }
        let spec = &command.spec;
        let view = SavedView {
            created_revision: current.map_or(revision, SavedView::incarnation),
            pinned: false,
            id: command.id.clone(),
            scope: command.scope.clone(),
            revision,
            spec: ViewSpec {
                description: spec
                    .description
                    .clone()
                    .or_else(|| current.and_then(|view| view.spec.description.clone())),
                icon: spec
                    .icon
                    .clone()
                    .or_else(|| current.and_then(|view| view.spec.icon.clone())),
                presentation: spec
                    .presentation
                    .clone()
                    .or_else(|| current.and_then(|view| view.spec.presentation.clone())),
                ..spec.clone()
            },
        };
        Ok(Decision::event(saved(&view)))
    }
}

/// Deletes the view `id` at revision `expected`.
#[derive(Clone, Debug)]
pub struct RemoveView {
    pub catalog: String,
    pub id: String,
    pub expected: u64,
}

impl Decider for RemoveView {
    type StreamId = str;
    type State = ViewCatalogState;
    type Event = v1::ViewCatalogEvent;
    type DecideError = ViewCatalogError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.catalog
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let current = state.catalog.views.get(&command.id).ok_or(ViewCatalogError::Missing)?;
        if current.revision != command.expected {
            return Err(ViewCatalogError::Conflict);
        }
        Ok(Decision::event(v1::ViewCatalogEvent {
            event: Some(ViewCatalogEventCase::Removed(Box::new(v1::ViewRemoved {
                id: command.id.clone(),
                revision: state.next_sequence()?,
            }))),
        }))
    }
}

/// Copies the view `source` at revision `expected` into the new view `id`. An empty name titles
/// the copy after its source.
#[derive(Clone, Debug)]
pub struct DuplicateView {
    pub catalog: String,
    pub source: String,
    pub expected: u64,
    pub id: String,
    pub name: String,
}

impl Decider for DuplicateView {
    type StreamId = str;
    type State = ViewCatalogState;
    type Event = v1::ViewCatalogEvent;
    type DecideError = ViewCatalogError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.catalog
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let views = &state.catalog.views;
        let source = views.get(&command.source).ok_or(ViewCatalogError::Missing)?;
        if source.revision != command.expected || views.contains_key(&command.id) {
            return Err(ViewCatalogError::Conflict);
        }
        if views.len() >= VIEW_LIMIT {
            return Err(ViewCatalogError::LimitReached);
        }
        let revision = state.next_sequence()?;
        let name = if command.name.is_empty() {
            let mut title = String::from("Copy of ");
            for c in source.spec.name.chars() {
                if title.len() + c.len_utf8() > NAME_LIMIT {
                    break;
                }
                title.push(c);
            }
            title
        } else {
            command.name.clone()
        };
        let view = SavedView {
            created_revision: revision,
            pinned: false,
            id: command.id.clone(),
            scope: "personal".into(),
            revision,
            spec: ViewSpec {
                name,
                ..source.spec.clone()
            },
        };
        Ok(Decision::event(saved(&view)))
    }
}

/// The view a pin change names.
#[derive(Clone, Debug)]
pub enum PinTarget {
    /// A view in this catalog, which must still be at revision `expected`.
    Own { id: String, expected: u64 },
    /// A view in another catalog, already checked by the caller.
    Other { coordinate: String, incarnation: u64 },
}

/// Pins or unpins a view for the catalog owner, and drops pins whose view no longer exists.
/// `others` holds the live views of the other catalogs the owner reads, by pin coordinate.
#[derive(Clone, Debug)]
pub struct PinView {
    pub catalog: String,
    pub target: PinTarget,
    pub pinned: bool,
    pub others: BTreeMap<String, u64>,
}

impl Decider for PinView {
    type StreamId = str;
    type State = ViewCatalogState;
    type Event = v1::ViewCatalogEvent;
    type DecideError = ViewCatalogError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.catalog
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let catalog = &state.catalog;
        let (coordinate, incarnation) = match &command.target {
            PinTarget::Own { id, expected } => {
                let view = catalog.views.get(id).ok_or(ViewCatalogError::Missing)?;
                if view.revision != *expected {
                    return Err(ViewCatalogError::Conflict);
                }
                (view.pin_key(), view.incarnation())
            }
            PinTarget::Other {
                coordinate,
                incarnation,
            } => (coordinate.clone(), *incarnation),
        };
        let mut live = command.others.clone();
        live.extend(catalog.views.values().map(|view| (view.pin_key(), view.incarnation())));
        let mut pins = catalog.pins.clone();
        pins.retain(|coordinate, generation| live.get(coordinate) == Some(generation));
        if command.pinned {
            pins.insert(coordinate, incarnation);
        } else {
            pins.remove(&coordinate);
        }
        if pins == catalog.pins {
            return Err(ViewCatalogError::Unchanged);
        }
        Ok(Decision::event(v1::ViewCatalogEvent {
            event: Some(ViewCatalogEventCase::PinsReplaced(Box::new(v1::ViewPinsReplaced {
                pins: pins_to_proto(&pins),
            }))),
        }))
    }
}

/// Copies a legacy stored catalog into an empty catalog stream.
#[derive(Clone, Debug)]
pub struct ImportViewCatalog {
    pub catalog: String,
    pub legacy: ViewCatalog,
}

impl Decider for ImportViewCatalog {
    type StreamId = str;
    type State = ViewCatalogState;
    type Event = v1::ViewCatalogEvent;
    type DecideError = ViewCatalogError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.catalog
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.initialized {
            return Err(ViewCatalogError::AlreadyImported);
        }
        Ok(Decision::event(v1::ViewCatalogEvent {
            event: Some(ViewCatalogEventCase::Imported(Box::new(v1::ViewCatalogImported {
                catalog: buffa::MessageField::some(catalog_to_proto(&command.legacy)),
            }))),
        }))
    }
}

fn saved(view: &SavedView) -> v1::ViewCatalogEvent {
    v1::ViewCatalogEvent {
        event: Some(ViewCatalogEventCase::Saved(Box::new(v1::ViewSaved {
            saved_view: buffa::MessageField::some(view_to_proto(view)),
        }))),
    }
}

fn inbox_to_proto(inbox: Inbox) -> v1::ViewInbox {
    match inbox {
        Inbox::All => v1::ViewInbox::All,
        Inbox::Assigned => v1::ViewInbox::Assigned,
        Inbox::Created => v1::ViewInbox::Created,
        Inbox::Mentioned => v1::ViewInbox::Mentioned,
        Inbox::Subscribed => v1::ViewInbox::Subscribed,
    }
}

fn inbox_from_proto(inbox: &buffa::EnumValue<v1::ViewInbox>) -> Result<Inbox, ViewCatalogError> {
    match inbox.as_known() {
        Some(v1::ViewInbox::All) => Ok(Inbox::All),
        Some(v1::ViewInbox::Assigned) => Ok(Inbox::Assigned),
        Some(v1::ViewInbox::Created) => Ok(Inbox::Created),
        Some(v1::ViewInbox::Mentioned) => Ok(Inbox::Mentioned),
        Some(v1::ViewInbox::Subscribed) => Ok(Inbox::Subscribed),
        _ => Err(ViewCatalogError::Invalid("view inbox")),
    }
}

fn json_from_proto(value: Option<&String>, what: &'static str) -> Result<Option<serde_json::Value>, ViewCatalogError> {
    value
        .map(|json| serde_json::from_str(json).map_err(|_| ViewCatalogError::Invalid(what)))
        .transpose()
}

fn view_to_proto(view: &SavedView) -> v1::SavedView {
    let spec = &view.spec;
    v1::SavedView {
        id: view.id.clone(),
        scope: view.scope.clone(),
        revision: view.revision,
        created_revision: view.incarnation(),
        spec: buffa::MessageField::some(v1::ViewSpec {
            name: spec.name.clone(),
            query: spec.query.clone(),
            layout: spec.layout.clone(),
            description: spec.description.clone(),
            icon: spec.icon.clone(),
            presentation_json: spec.presentation.as_ref().map(serde_json::Value::to_string),
            filter_json: spec.filter.as_ref().map(serde_json::Value::to_string),
            inbox: spec.inbox.map(|inbox| inbox_to_proto(inbox).into()),
        }),
    }
}

fn view_from_proto(view: &v1::SavedView) -> Result<SavedView, ViewCatalogError> {
    let spec = view.spec.as_option().ok_or(ViewCatalogError::Invalid("view spec"))?;
    Ok(SavedView {
        created_revision: view.created_revision,
        pinned: false,
        id: view.id.clone(),
        scope: view.scope.clone(),
        revision: view.revision,
        spec: ViewSpec {
            description: spec.description.clone(),
            icon: spec.icon.clone(),
            presentation: json_from_proto(spec.presentation_json.as_ref(), "view presentation")?,
            name: spec.name.clone(),
            query: spec.query.clone(),
            layout: spec.layout.clone(),
            filter: json_from_proto(spec.filter_json.as_ref(), "view filter")?,
            inbox: spec.inbox.as_ref().map(inbox_from_proto).transpose()?,
        },
    })
}

fn pins_to_proto(pins: &BTreeMap<String, u64>) -> Vec<v1::ViewPin> {
    pins.iter()
        .map(|(coordinate, incarnation)| v1::ViewPin {
            coordinate: coordinate.clone(),
            incarnation: *incarnation,
        })
        .collect()
}

fn pins_from_proto(pins: &[v1::ViewPin]) -> BTreeMap<String, u64> {
    pins.iter()
        .map(|pin| (pin.coordinate.clone(), pin.incarnation))
        .collect()
}

fn catalog_to_proto(catalog: &ViewCatalog) -> v1::ViewCatalog {
    v1::ViewCatalog {
        sequence: catalog.sequence,
        views: catalog.views.values().map(view_to_proto).collect(),
        pins: pins_to_proto(&catalog.pins),
    }
}

fn catalog_from_proto(catalog: &v1::ViewCatalog) -> Result<ViewCatalog, ViewCatalogError> {
    Ok(ViewCatalog {
        pins: pins_from_proto(&catalog.pins),
        sequence: catalog.sequence,
        views: catalog
            .views
            .iter()
            .map(|view| view_from_proto(view).map(|view| (view.id.clone(), view)))
            .collect::<Result<_, _>>()?,
    })
}

impl StateSnapshot for ViewCatalogState {
    type Payload = Self;
}

impl AsRef<Self> for ViewCatalogState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for ViewCatalogState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        <state_v1::ViewCatalogStateSnapshot as SnapshotType>::snapshot_type()
    }
}

impl SnapshotPayloadEncode for ViewCatalogState {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        <state_v1::ViewCatalogStateSnapshot as SnapshotPayloadEncode>::encode(&state_v1::ViewCatalogStateSnapshot {
            catalog: buffa::MessageField::some(catalog_to_proto(&self.catalog)),
            initialized: self.initialized,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ViewCatalogSnapshotDecodeError {
    #[error(transparent)]
    Protobuf(#[from] ViewCatalogStateSnapshotPayloadError),
    #[error(transparent)]
    Catalog(#[from] ViewCatalogError),
}

impl SnapshotPayloadDecode for ViewCatalogState {
    type Error = ViewCatalogSnapshotDecodeError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        let snapshot = <state_v1::ViewCatalogStateSnapshot as SnapshotPayloadDecode>::decode(payload)?;
        Ok(Self {
            catalog: catalog_from_proto(
                snapshot
                    .catalog
                    .as_option()
                    .ok_or(ViewCatalogError::Invalid("view catalog"))?,
            )?,
            initialized: snapshot.initialized,
        })
    }
}

#[cfg(test)]
mod tests;
