//! Choosing which credential a session runs on.
//!
//! A row is a [`Choice`] rather than an index into a list nobody names, because
//! the list changes shape between stages and a caller holding index 2 across
//! that change is holding the wrong row.

use trogonai_harness_text::menu_query::{Field, Query, filter_floor};
use trogonai_harness_types::{CredentialSource, ProviderId};

use crate::provider_catalog::ProviderEntry;

use crate::credentials::{StoredKeyReadStatus, source_label};
use crate::entry::Keystroke;
use crate::sign_in::{SignInSnapshot, Team};
use crate::status::MISSING_SOURCE_LABEL;

mod constants;
pub use constants::{CREDENTIAL_SOURCE_ORDER, MAX_TEAM_QUERY_BYTES};

/// Which credential sources a machine has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceSet {
    /// Whether each source in [`CREDENTIAL_SOURCE_ORDER`] is there.
    present: [bool; CREDENTIAL_SOURCE_ORDER.len()],
}

impl SourceSet {
    /// A machine with none of them.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            present: [false; CREDENTIAL_SOURCE_ORDER.len()],
        }
    }

    /// The position a source holds in resolution order, if it holds one.
    ///
    /// [`CredentialSource::HostManaged`] holds none, so a set neither gains nor
    /// reports it.
    const fn slot(source: CredentialSource) -> Option<usize> {
        match source {
            CredentialSource::VercelOidcToken => Some(0),
            CredentialSource::AiGatewayApiKey => Some(1),
            CredentialSource::TrogonaiLogin => Some(2),
            CredentialSource::StoredKey => Some(3),
            CredentialSource::ChatgptSubscription => Some(4),
            CredentialSource::GrokSubscription => Some(5),
            CredentialSource::HostManaged | CredentialSource::Configured => None,
        }
    }

    /// The same set, with this source in it.
    #[must_use]
    pub const fn with(mut self, source: CredentialSource) -> Self {
        self.insert(source);
        self
    }

    /// Records that this source is there.
    pub const fn insert(&mut self, source: CredentialSource) {
        if let Some(slot) = Self::slot(source) {
            self.present[slot] = true;
        }
    }

    /// Records that this source is not there.
    pub const fn remove(&mut self, source: CredentialSource) {
        if let Some(slot) = Self::slot(source) {
            self.present[slot] = false;
        }
    }

    /// Whether this source is there.
    #[must_use]
    pub const fn contains(&self, source: CredentialSource) -> bool {
        match Self::slot(source) {
            Some(slot) => self.present[slot],
            None => false,
        }
    }

    /// How many are there.
    #[must_use]
    pub fn count(&self) -> usize {
        self.present.iter().filter(|present| **present).count()
    }

    /// Whether none are.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// The sources there are, in resolution order.
    pub fn iter(&self) -> impl Iterator<Item = CredentialSource> + '_ {
        CREDENTIAL_SOURCE_ORDER
            .into_iter()
            .filter(|source| self.contains(*source))
    }

    /// The source at this position, counting only the ones there are.
    #[must_use]
    pub fn at(&self, index: usize) -> Option<CredentialSource> {
        self.iter().nth(index)
    }
}

impl FromIterator<CredentialSource> for SourceSet {
    fn from_iter<I: IntoIterator<Item = CredentialSource>>(sources: I) -> Self {
        let mut set = Self::empty();
        for source in sources {
            set.insert(source);
        }
        set
    }
}

/// Something a person can do about which credential answers for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcquisitionAction {
    /// Open the list of ways to connect.
    Connections,
    /// Sign in.
    Login,
    /// Sign in with a Codex subscription.
    ChatgptLogin,
    /// Sign in with a Grok subscription.
    GrokLogin,
    /// Save an API key.
    Setup,
    /// Put the session in a different team.
    ChangeTeam,
    /// Pick a different credential than precedence would.
    SwitchCredential,
    /// Pick a different provider route.
    SwitchProvider,
    /// Forget a remembered choice, so resolution goes back to precedence.
    ///
    /// Without this the only way back would be editing the settings file by
    /// hand.
    Automatic,
}

/// Which screen of the picker a person is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PickerStage {
    /// The list of things that can be done.
    #[default]
    Root,
    /// The ways to connect.
    Connections,
    /// The provider routes to run on.
    Provider,
    /// Waiting on a sign-in.
    SignIn,
    /// Typing an API key.
    ApiKey,
    /// Picking a team.
    ChangeTeam,
    /// Picking a credential.
    SwitchCredential,
}

/// A row of the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Run on this provider route.
    Provider(ProviderId),
    /// Run on this credential.
    Source(CredentialSource),
    /// Do this.
    Action(AcquisitionAction),
    /// Join this team, by its position in the list that was fetched.
    Team(usize),
}

/// What the picker shows.
///
/// Here they are borrowed with a lifetime, so a view cannot outlive what it is a view of.
#[derive(Debug, Clone)]
pub struct PickerView<'a> {
    /// Whether the picker is on screen at all.
    pub active: bool,
    /// The credentials this machine has.
    pub available_sources: SourceSet,
    /// The row a person is on.
    pub selected_choice: Option<Choice>,
    /// The credential answering right now.
    pub active_source: Option<CredentialSource>,
    /// The provider route answering right now.
    pub active_provider: ProviderId,
    /// Whether this is the first run, where the picker is skippable and offers
    /// nothing but the two ways to get a credential.
    pub include_skip: bool,
    /// Which screen the person is on.
    pub stage: PickerStage,
    /// Whether a signed-in session is there to change the team of.
    pub trogonai_login_session_available: bool,
    /// The teams that were fetched.
    pub teams: &'a [Team],
    /// The team the session is in.
    pub current_team: Option<&'a str>,
    /// What the person has typed to narrow the teams.
    pub team_query: &'a str,
    /// How far a sign-in has got.
    pub sign_in: SignInSnapshot,
    /// How many characters of an API key have been typed.
    pub api_key_mask_count: usize,
    /// Whether the manual authorization-code field is showing.
    pub sign_in_code_visible: bool,
    /// How many characters of a manual authorization code have been typed.
    pub sign_in_code_mask_count: usize,
}

impl Default for PickerView<'_> {
    fn default() -> Self {
        Self {
            active: false,
            available_sources: SourceSet::empty(),
            selected_choice: None,
            active_source: None,
            active_provider: ProviderId::Gateway,
            include_skip: false,
            stage: PickerStage::Root,
            trogonai_login_session_available: false,
            teams: &[],
            current_team: None,
            team_query: "",
            sign_in: SignInSnapshot::default(),
            api_key_mask_count: 0,
            sign_in_code_visible: false,
            sign_in_code_mask_count: 0,
        }
    }
}

impl PickerView<'_> {
    /// What the credential answering right now is called.
    #[must_use]
    pub fn active_source_label(&self) -> &'static str {
        self.active_source.map_or(MISSING_SOURCE_LABEL, source_label)
    }

    /// How many rows this screen has.
    #[must_use]
    pub fn choice_count(&self) -> usize {
        match self.stage {
            PickerStage::Root => {
                if self.include_skip {
                    connection_choice_count()
                } else if cfg!(target_arch = "wasm32") {
                    3
                } else {
                    4
                }
            }
            PickerStage::Connections => connection_choice_count(),
            PickerStage::Provider => provider_choice_count(),
            PickerStage::SignIn | PickerStage::ApiKey => 0,
            PickerStage::ChangeTeam => self.matching_teams().count(),
            PickerStage::SwitchCredential => gateway_source_count(self.available_sources) + 1,
        }
    }

    /// The row at this position, if the screen has one.
    #[must_use]
    pub fn choice_at(&self, index: usize) -> Option<Choice> {
        match self.stage {
            PickerStage::Root => {
                if self.include_skip {
                    connection_choice_at(index)
                } else if cfg!(target_arch = "wasm32") {
                    match index {
                        0 => Some(Choice::Action(AcquisitionAction::Connections)),
                        1 => Some(Choice::Action(AcquisitionAction::ChangeTeam)),
                        2 => Some(Choice::Action(AcquisitionAction::SwitchCredential)),
                        _ => None,
                    }
                } else {
                    match index {
                        0 => Some(Choice::Action(AcquisitionAction::Connections)),
                        1 => Some(Choice::Action(AcquisitionAction::SwitchProvider)),
                        2 => Some(Choice::Action(AcquisitionAction::ChangeTeam)),
                        3 => Some(Choice::Action(AcquisitionAction::SwitchCredential)),
                        _ => None,
                    }
                }
            }
            PickerStage::Connections => connection_choice_at(index),
            PickerStage::Provider => provider_choice_at(index),
            PickerStage::SignIn | PickerStage::ApiKey => None,
            PickerStage::ChangeTeam => self
                .matching_teams()
                .nth(index)
                .map(|(position, _)| Choice::Team(position)),
            PickerStage::SwitchCredential => {
                let count = gateway_source_count(self.available_sources);
                if index < count {
                    gateway_source_at(self.available_sources, index).map(Choice::Source)
                } else if index == count {
                    Some(Choice::Action(AcquisitionAction::Automatic))
                } else {
                    None
                }
            }
        }
    }

    /// Whether this row is the one a person is on.
    #[must_use]
    pub fn choice_is_selected(&self, choice: Choice) -> bool {
        self.selected_choice == Some(choice)
    }

    /// Where the row a person is on sits in this screen.
    #[must_use]
    pub fn selected_index(&self) -> usize {
        let Some(selected) = self.selected_choice else {
            return 0;
        };
        (0..self.choice_count())
            .find(|index| self.choice_at(*index) == Some(selected))
            .unwrap_or(0)
    }

    /// What this row says.
    #[must_use]
    pub fn choice_label(&self, choice: Choice) -> &str {
        match choice {
            Choice::Provider(provider) => match ProviderEntry::of(provider) {
                Some(entry) => entry.route_name,
                None => "configured provider",
            },
            Choice::Source(source) => source_label(source),
            Choice::Action(action) => match action {
                AcquisitionAction::Connections => "Connections",
                AcquisitionAction::Login => "Sign in with Vercel",
                AcquisitionAction::ChatgptLogin => "Sign in with Codex",
                AcquisitionAction::GrokLogin => "Sign in with Grok",
                AcquisitionAction::Setup => {
                    if self.include_skip {
                        "Add an API key"
                    } else {
                        "API key"
                    }
                }
                AcquisitionAction::ChangeTeam => "Change team",
                AcquisitionAction::SwitchCredential => "Switch credential",
                AcquisitionAction::SwitchProvider => "Switch provider",
                AcquisitionAction::Automatic => "Automatic",
            },
            Choice::Team(index) => self.teams.get(index).map_or("", Team::name),
        }
    }

    /// What this row says underneath.
    #[must_use]
    pub fn choice_description(&self, choice: Choice) -> &'static str {
        match choice {
            Choice::Provider(provider) => {
                if provider == self.active_provider {
                    "current"
                } else {
                    "available"
                }
            }
            Choice::Source(source) => {
                if self.active_source == Some(source) {
                    "current"
                } else {
                    "available"
                }
            }
            Choice::Action(action) => match action {
                AcquisitionAction::Connections => "",
                AcquisitionAction::Login => {
                    if self.trogonai_login_session_available {
                        "connected"
                    } else {
                        ""
                    }
                }
                AcquisitionAction::ChatgptLogin => {
                    if self.available_sources.contains(CredentialSource::ChatgptSubscription) {
                        "connected"
                    } else {
                        ""
                    }
                }
                AcquisitionAction::GrokLogin => {
                    if self.available_sources.contains(CredentialSource::GrokSubscription) {
                        "connected"
                    } else {
                        ""
                    }
                }
                AcquisitionAction::Setup | AcquisitionAction::SwitchCredential | AcquisitionAction::SwitchProvider => {
                    ""
                }
                AcquisitionAction::Automatic => "use the first available source",
                AcquisitionAction::ChangeTeam => {
                    if self.trogonai_login_session_available {
                        "choose a team"
                    } else {
                        "sign in first"
                    }
                }
            },
            Choice::Team(index) => {
                if self.team_is_current(index) {
                    "current"
                } else {
                    ""
                }
            }
        }
    }

    /// Whether this row can be taken.
    #[must_use]
    pub fn choice_enabled(&self, choice: Choice) -> bool {
        match choice {
            Choice::Action(action) => {
                (action != AcquisitionAction::ChangeTeam || self.trogonai_login_session_available)
                    && (!cfg!(target_arch = "wasm32")
                        || (action != AcquisitionAction::ChatgptLogin && action != AcquisitionAction::GrokLogin))
            }
            Choice::Provider(_) | Choice::Source(_) | Choice::Team(_) => true,
        }
    }

    /// Where the team the session is already in sits in the list.
    #[must_use]
    pub fn current_team_index(&self) -> Option<usize> {
        (0..self.teams.len()).find(|index| self.team_is_current(*index))
    }

    /// Whether this team is the one the session is already in.
    fn team_is_current(&self, index: usize) -> bool {
        let Some(team) = self.teams.get(index) else {
            return false;
        };
        self.current_team.is_some_and(|current| team.is_named_by(current))
    }

    /// The teams the typed query leaves, with where each sits in the full list.
    fn matching_teams(&self) -> impl Iterator<Item = (usize, &Team)> {
        let query = Query::new(self.team_query);
        let rank = move |team: &Team| query.rank(&[Field::name(team.name()), Field::name(team.slug())]);
        let floor = filter_floor(self.teams.iter().map(&rank));
        self.teams
            .iter()
            .enumerate()
            .filter(move |(_, team)| rank(team).is_some_and(|(tier, _)| tier >= floor))
    }
}

/// What a person has typed to narrow the list of teams.
///
/// Bytes rather than text, because a character arrives one byte at a time from a
/// terminal and the field has to hold the halves of one. Reading it back gives
/// up a trailing half-character, which matches nothing anyway and is not
/// something a caller should have to think about.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TeamQuery {
    typed: Vec<u8>,
}

impl TeamQuery {
    /// A query nobody has typed into.
    #[must_use]
    pub const fn new() -> Self {
        Self { typed: Vec::new() }
    }

    /// Whether this byte is text a query is narrowed with.
    ///
    /// Unlike the API key field, this one shares the keyboard with the list
    /// behind it: a control byte here is Enter taking the highlighted team or
    /// Escape leaving, so whether the field wants it has to be answerable
    /// before it is offered one.
    #[must_use]
    pub const fn is_text(byte: u8) -> bool {
        byte >= 0x20 && byte != 0x7f
    }

    /// Takes one byte from the keyboard.
    ///
    /// A control byte is ignored rather than filtered on, and so is a byte past
    /// the ceiling. Both are [`Keystroke::Ignored`]: the press was meant for
    /// this field and changed nothing.
    pub fn push(&mut self, byte: u8) -> Keystroke {
        if !Self::is_text(byte) || self.typed.len() >= MAX_TEAM_QUERY_BYTES {
            return Keystroke::Ignored;
        }
        self.typed.push(byte);
        Keystroke::Accepted
    }

    /// Removes the last character.
    ///
    /// A character and not a byte, because a person who typed one accented
    /// letter pressed one key and expects one press to undo it.
    pub fn delete(&mut self) -> Keystroke {
        let Some(last) = self.typed.len().checked_sub(1) else {
            return Keystroke::Ignored;
        };
        self.typed.truncate(character_start(&self.typed, last));
        Keystroke::Accepted
    }

    /// What has been typed, up to the last whole character.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match std::str::from_utf8(&self.typed) {
            Ok(text) => text,
            Err(error) => std::str::from_utf8(&self.typed[..error.valid_up_to()])
                .expect("the bytes before the first bad one are text"),
        }
    }

    /// Whether nothing has been typed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.typed.is_empty()
    }

    /// Forgets what was typed, which is what leaving the team picker does.
    pub fn clear(&mut self) {
        self.typed.clear();
    }
}

/// The start of the character `index` is part of.
fn character_start(typed: &[u8], index: usize) -> usize {
    let mut start = index.min(typed.len());
    while start > 0 && start < typed.len() && typed[start] & 0b1100_0000 == 0b1000_0000 {
        start -= 1;
    }
    start
}

/// How many connection rows the picker offers.
#[must_use]
pub const fn connection_choice_count() -> usize {
    if cfg!(target_arch = "wasm32") { 2 } else { 4 }
}

/// The connection row at this position, if there is one.
#[must_use]
pub fn connection_choice_at(index: usize) -> Option<Choice> {
    if cfg!(target_arch = "wasm32") {
        match index {
            0 => Some(Choice::Action(AcquisitionAction::Login)),
            1 => Some(Choice::Action(AcquisitionAction::Setup)),
            _ => None,
        }
    } else {
        match index {
            0 => Some(Choice::Action(AcquisitionAction::Login)),
            1 => Some(Choice::Action(AcquisitionAction::ChatgptLogin)),
            2 => Some(Choice::Action(AcquisitionAction::GrokLogin)),
            3 => Some(Choice::Action(AcquisitionAction::Setup)),
            _ => None,
        }
    }
}

/// How many gateway credential sources appear on the switch screen.
///
/// Subscription sources have their own provider routes and are not offered here.
#[must_use]
pub fn gateway_source_count(sources: SourceSet) -> usize {
    sources
        .iter()
        .filter(|source| {
            !matches!(
                source,
                CredentialSource::ChatgptSubscription | CredentialSource::GrokSubscription
            )
        })
        .count()
}

/// The gateway credential source at this position on the switch screen.
#[must_use]
pub fn gateway_source_at(sources: SourceSet, index: usize) -> Option<CredentialSource> {
    sources
        .iter()
        .filter(|source| {
            !matches!(
                source,
                CredentialSource::ChatgptSubscription | CredentialSource::GrokSubscription
            )
        })
        .nth(index)
}

const fn provider_choice_count() -> usize {
    if cfg!(target_arch = "wasm32") { 2 } else { 3 }
}

const fn provider_choice_at(index: usize) -> Option<Choice> {
    match index {
        0 => Some(Choice::Provider(ProviderId::Gateway)),
        1 => Some(Choice::Provider(ProviderId::Codex)),
        2 if !cfg!(target_arch = "wasm32") => Some(Choice::Provider(ProviderId::Grok)),
        _ => None,
    }
}

/// Whether a session is in a team, when that can be answered at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayTeamStatus {
    /// It names one.
    Set,
    /// It names none.
    Unset,
    /// Nothing is signed in, so there is nothing to have a team.
    Unknown,
}

impl GatewayTeamStatus {
    /// What this status is reported as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Unset => "unset",
            Self::Unknown => "unknown",
        }
    }
}

/// What the auth screen says about a session that is already running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// The credential answering right now.
    pub active_source: Option<CredentialSource>,
    /// The credentials that are there and are not answering.
    pub available_inactive_sources: SourceSet,
    /// The team the session is in.
    pub selected_team: Option<String>,
    /// Whether the active credential can be renewed without signing in again.
    pub refreshable: bool,
    /// What reading the saved key came to.
    pub stored_key_status: StoredKeyReadStatus,
    /// Whether the person passed on the first-run picker.
    pub onboarding_skipped: bool,
}

impl View {
    /// What the credential answering right now is called.
    #[must_use]
    pub fn active_source_label(&self) -> &'static str {
        self.active_source.map_or(MISSING_SOURCE_LABEL, source_label)
    }

    /// Whether the session is in a team.
    #[must_use]
    pub const fn gateway_team_status(&self) -> GatewayTeamStatus {
        if self.active_source.is_none() {
            return GatewayTeamStatus::Unknown;
        }
        if self.selected_team.is_none() {
            GatewayTeamStatus::Unset
        } else {
            GatewayTeamStatus::Set
        }
    }
}

#[cfg(test)]
mod tests;
