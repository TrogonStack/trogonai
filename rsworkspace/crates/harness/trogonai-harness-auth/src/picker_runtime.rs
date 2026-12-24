//! Where a person is inside the credential screen.
//!
//! What the screen shows depends on both, so [`PickerRuntime::view`] is given
//! the session rather than holding it.

use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_types::ProviderId;

use crate::entry::{ApiKeyEntry, Keystroke, MAX_API_KEY_MASK_GLYPHS, ManualCodeEntry};
use crate::picker::{AcquisitionAction, Choice, PickerStage, PickerView, TeamQuery};
use crate::runtime::AuthRuntime;
use crate::secret::SecretBytes;
use crate::sign_in::{PreparedLogin, SignInSnapshot};
use crate::teams::TeamSelection;

/// Which screen backing out of a stage returns to.
///
/// The two names are the two values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PickerParent {
    /// The stage was opened from somewhere else, so leaving it closes the screen.
    #[default]
    Elsewhere,
    /// The stage was opened from the root screen, which is what leaving returns to.
    Root,
}

/// Which way a keypress moves the highlighted row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerMove {
    /// Towards the top of the list, wrapping to the bottom.
    Previous,
    /// Towards the bottom of the list, wrapping to the top.
    Next,
}

/// Why the API key field was emptied.
///
/// Only ever read into a trace line. A key that was typed and then went away
/// without being saved is worth being able to account for, because the field
/// holding it is the one place a key is resident in the clear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApiKeyExit {
    /// The person backed out of the field.
    Cancel,
    /// The key was handed over to be saved.
    Saved,
    /// Another screen took the place of this one.
    ScreenReplacement,
}

impl ApiKeyExit {
    /// One word for a trace line.
    const fn label(self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Saved => "saved",
            Self::ScreenReplacement => "screen_replacement",
        }
    }
}

/// The credential screen, and where a person is inside it.
#[derive(Debug)]
pub struct PickerRuntime {
    /// Whether the screen is up at all.
    active: bool,
    /// Whether this is the first run, where the screen can be passed on.
    include_skip: bool,
    /// Which of the five screens is showing.
    stage: PickerStage,
    /// The row the person is on.
    selection: Option<Choice>,
    /// The teams being chosen between, once they have been fetched.
    teams: Option<TeamSelection>,
    /// What the person has typed to narrow the teams.
    query: TeamQuery,
    /// An API key partway through being typed.
    api_key: ApiKeyEntry,
    /// The sign-in being waited on, and what to show while it is.
    sign_in: Option<PreparedLogin>,
    /// What the sign-in screen shows before, or instead of, a prepared login.
    sign_in_snapshot: Option<SignInSnapshot>,
    /// Where backing out of the sign-in screen goes.
    sign_in_parent: PickerParent,
    /// Whether the manual authorization-code field is showing.
    sign_in_code_visible: bool,
    /// A manual authorization code partway through being typed.
    manual_code: ManualCodeEntry,
    /// Where backing out of the API key screen goes.
    api_key_parent: PickerParent,
    /// The key field is rendered inline rather than as a staged panel.
    api_key_inline: bool,
    /// Where a key going away without being saved is recorded.
    tracer: Tracer,
    /// The provider route the screen was opened for.
    active_provider: ProviderId,
}

impl Default for PickerRuntime {
    fn default() -> Self {
        Self {
            active: false,
            include_skip: false,
            stage: PickerStage::Root,
            selection: None,
            teams: None,
            query: TeamQuery::new(),
            api_key: ApiKeyEntry::default(),
            sign_in: None,
            sign_in_snapshot: None,
            sign_in_parent: PickerParent::Elsewhere,
            sign_in_code_visible: false,
            manual_code: ManualCodeEntry::new(),
            api_key_parent: PickerParent::Elsewhere,
            api_key_inline: false,
            tracer: Tracer::default(),
            active_provider: ProviderId::Gateway,
        }
    }
}

impl PickerRuntime {
    /// A screen nobody has opened.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The same screen, recording what it clears.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Opens the screen on its root, as a person asking to change credential.
    pub fn open(&mut self, session: &AuthRuntime) {
        self.open_for_provider(session, ProviderId::Gateway, false);
    }

    /// Opens the screen on its root for one provider route.
    pub fn open_for_provider(&mut self, session: &AuthRuntime, active_provider: ProviderId, include_skip: bool) {
        self.active_provider = active_provider;
        self.open_root(session, include_skip);
    }

    /// Opens the screen on its root, as the first run, where it can be passed on.
    pub fn open_onboarding(&mut self, session: &AuthRuntime) {
        self.open_root(session, true);
    }

    /// Opens the root screen, skippable or not.
    fn open_root(&mut self, session: &AuthRuntime, include_skip: bool) {
        self.leave_sign_in();
        self.leave_api_key(ApiKeyExit::ScreenReplacement);
        self.clear_teams();
        self.active = true;
        self.include_skip = include_skip;
        self.stage = PickerStage::Root;
        self.selection = self.view(session).choice_at(0);
    }

    /// What the screen shows, given the session it is a screen for.
    #[must_use]
    pub fn view<'a>(&'a self, session: &AuthRuntime) -> PickerView<'a> {
        PickerView {
            active: self.active,
            available_sources: session.source_inventory(),
            selected_choice: self.selection,
            active_source: session.credential_source(),
            active_provider: self.active_provider,
            include_skip: self.include_skip,
            stage: self.stage,
            trogonai_login_session_available: session.trogonai_login_session_available(),
            teams: self.teams.as_ref().map_or(&[], TeamSelection::teams),
            current_team: self.teams.as_ref().and_then(TeamSelection::current_team),
            team_query: self.query.as_str(),
            sign_in: self
                .sign_in
                .as_ref()
                .map(PreparedLogin::snapshot)
                .or_else(|| self.sign_in_snapshot.clone())
                .unwrap_or_default(),
            api_key_mask_count: self.api_key.mask_count(),
            sign_in_code_visible: self.sign_in_code_visible,
            sign_in_code_mask_count: self.manual_code.mask_count(),
        }
    }

    /// Moves the highlighted row, wrapping at either end.
    ///
    /// Answers whether the press was the screen's to act on, which is not the
    /// same as whether anything moved: a list of one row absorbs the press and
    /// stays where it is.
    pub fn move_selection(&mut self, session: &AuthRuntime, direction: PickerMove) -> bool {
        if !self.active {
            return false;
        }
        let view = self.view(session);
        let count = view.choice_count();
        if count < 2 {
            return false;
        }
        let selected = view.selected_index();
        let next = match direction {
            PickerMove::Previous if selected == 0 => count - 1,
            PickerMove::Previous => selected - 1,
            PickerMove::Next if selected + 1 == count => 0,
            PickerMove::Next => selected + 1,
        };
        self.selection = view.choice_at(next);
        true
    }

    /// Shows the teams an account reaches, starting on the one it is in.
    pub fn open_team_picker(&mut self, session: &AuthRuntime, teams: TeamSelection) {
        self.leave_sign_in();
        self.leave_api_key(ApiKeyExit::ScreenReplacement);
        self.clear_teams();
        self.teams = Some(teams);
        self.stage = PickerStage::ChangeTeam;
        self.reset_team_selection(session);
    }

    /// Whether the person is choosing a team right now.
    #[must_use]
    pub const fn team_picker_active(&self) -> bool {
        self.active && matches!(self.stage, PickerStage::ChangeTeam)
    }

    /// The teams being chosen between, while that is what is on screen.
    #[must_use]
    pub fn team_selection(&self) -> Option<&TeamSelection> {
        self.team_picker_active().then_some(self.teams.as_ref())?
    }

    /// The loaded team list regardless of which picker presents it.
    #[must_use]
    pub fn loaded_team_selection(&self) -> Option<&TeamSelection> {
        self.teams.as_ref()
    }

    /// Drops a team list when the staged picker is not showing teams.
    pub fn release_loaded_team_selection(&mut self) {
        if self.active {
            return;
        }
        self.clear_teams();
    }

    /// Takes one typed byte into the team query.
    ///
    /// Answers whether the press was the screen's to act on, which a byte that
    /// is not text is not: the list behind the field is still waiting for Enter
    /// to take the row it is on. Narrowing the list moves the highlight back to
    /// the top of what is left, because the row it was on may no longer be
    /// there.
    pub fn type_team_query(&mut self, session: &AuthRuntime, byte: u8) -> bool {
        if !self.team_picker_active() || !TeamQuery::is_text(byte) {
            return false;
        }
        if self.query.push(byte) == Keystroke::Accepted {
            self.reset_team_selection(session);
        }
        true
    }

    /// Removes the last character of the team query.
    pub fn delete_team_query(&mut self, session: &AuthRuntime) -> bool {
        if !self.team_picker_active() {
            return false;
        }
        if self.query.delete() == Keystroke::Accepted {
            self.reset_team_selection(session);
        }
        true
    }

    /// Shows the ways to connect.
    pub fn open_connections(&mut self, session: &AuthRuntime) {
        self.leave_sign_in();
        self.leave_api_key(ApiKeyExit::ScreenReplacement);
        self.clear_teams();
        self.active = true;
        self.stage = PickerStage::Connections;
        self.selection = self.view(session).choice_at(0);
    }

    /// Shows the provider routes to run on.
    pub fn open_provider(&mut self, session: &AuthRuntime) {
        self.leave_sign_in();
        self.leave_api_key(ApiKeyExit::ScreenReplacement);
        self.clear_teams();
        self.active = true;
        self.stage = PickerStage::Provider;
        self.selection = self.view(session).choice_at(0);
    }

    /// Shows the credentials this machine holds, starting on the one in use.
    pub fn open_switch_credential(&mut self, session: &AuthRuntime) {
        self.leave_sign_in();
        self.leave_api_key(ApiKeyExit::ScreenReplacement);
        self.stage = PickerStage::SwitchCredential;
        self.selection = match session.credential_source() {
            Some(source) => Some(Choice::Source(source)),
            None => self.view(session).choice_at(0),
        };
    }

    /// Shows the field an API key is typed into.
    pub fn open_api_key(&mut self, parent: PickerParent) {
        self.open_api_key_with_parent(parent, false);
    }

    fn open_api_key_with_parent(&mut self, parent: PickerParent, inline: bool) {
        self.leave_sign_in();
        self.leave_api_key(ApiKeyExit::ScreenReplacement);
        self.clear_teams();
        self.active = true;
        self.stage = PickerStage::ApiKey;
        self.selection = None;
        self.api_key_parent = parent;
        self.api_key_inline = inline;
    }

    /// Whether the inline `/provider` key field is active.
    #[must_use]
    pub fn api_key_inline_active(&self) -> bool {
        self.api_key_entry_active() && self.api_key_inline
    }

    /// How many mask glyphs the inline key field should show.
    #[must_use]
    pub fn api_key_mask_count(&self) -> usize {
        self.api_key.len().min(MAX_API_KEY_MASK_GLYPHS)
    }

    /// Leaves the inline key field without saving and closes the screen.
    pub fn cancel_inline_api_key_entry(&mut self) {
        if !self.api_key_inline_active() {
            return;
        }
        self.leave_api_key(ApiKeyExit::ScreenReplacement);
        self.active = false;
        self.stage = PickerStage::Root;
        self.api_key_inline = false;
    }

    /// Whether an API key is being typed right now.
    #[must_use]
    pub const fn api_key_entry_active(&self) -> bool {
        self.active && matches!(self.stage, PickerStage::ApiKey)
    }

    /// Takes one typed byte into the API key field.
    pub fn type_api_key(&mut self, byte: u8) -> bool {
        if !self.api_key_entry_active() {
            return false;
        }
        self.api_key.push(byte);
        true
    }

    /// Removes the last byte of the API key.
    pub fn delete_api_key(&mut self) -> bool {
        if !self.api_key_entry_active() {
            return false;
        }
        self.api_key.delete();
        true
    }

    /// Hands the typed key over and leaves the field.
    ///
    /// The screen moves on before the answer arrives, and a field opened from
    /// the root returns there with the row that opened it highlighted.
    pub fn take_api_key(&mut self) -> Option<SecretBytes> {
        if !self.api_key_entry_active() || self.api_key.is_empty() {
            return None;
        }
        let key = self.api_key.take();
        let parent = self.api_key_parent;
        self.leave_api_key(ApiKeyExit::Saved);
        self.active = parent == PickerParent::Root;
        self.stage = PickerStage::Root;
        self.selection = (parent == PickerParent::Root).then_some(Choice::Action(AcquisitionAction::Setup));
        Some(key)
    }

    /// Shows the sign-in screen before there is anything to approve, so the
    /// person sees the work has started while the issuer is being asked.
    pub fn open_sign_in_starting(&mut self, provider_label: &str, parent: PickerParent) {
        self.leave_sign_in();
        self.leave_api_key(ApiKeyExit::ScreenReplacement);
        self.clear_teams();
        self.active = true;
        self.stage = PickerStage::SignIn;
        self.selection = None;
        self.sign_in = None;
        self.sign_in_snapshot = Some(SignInSnapshot::starting(provider_label));
        self.sign_in_parent = parent;
    }

    /// Fills a starting sign-in screen with the code that was asked for.
    ///
    /// Answers whether the screen was still waiting for it.
    pub fn attach_prepared_sign_in(&mut self, prepared: PreparedLogin) -> bool {
        if !self.sign_in_entry_active() || self.sign_in.is_some() {
            return false;
        }
        self.sign_in = Some(prepared);
        self.sign_in_snapshot = None;
        true
    }

    /// Shows where a browser sign-in is waiting, on a screen that has no code.
    ///
    /// Answers whether a screen without a prepared login was showing.
    pub fn show_browser_sign_in(&mut self, provider_label: &str, authorize_uri: &str) -> bool {
        if !self.sign_in_entry_active() || self.sign_in.is_some() {
            return false;
        }
        self.sign_in_snapshot = Some(SignInSnapshot::awaiting_browser(provider_label, authorize_uri));
        true
    }

    /// Whether a sign-in is on screen right now.
    #[must_use]
    pub const fn sign_in_entry_active(&self) -> bool {
        self.active && matches!(self.stage, PickerStage::SignIn)
    }

    /// Whether the manual authorization-code field is accepting input.
    #[must_use]
    pub fn sign_in_code_entry_active(&self) -> bool {
        self.sign_in_entry_active()
            && self
                .sign_in
                .as_ref()
                .is_some_and(|prepared| prepared.snapshot().accepts_manual_code())
            && self.sign_in_code_visible
    }

    /// Shows or hides the manual authorization-code field.
    pub fn toggle_sign_in_code_entry(&mut self) -> bool {
        if !self.sign_in_entry_active() {
            return false;
        }
        let Some(prepared) = self.sign_in.as_ref() else {
            return false;
        };
        if !prepared.snapshot().accepts_manual_code() {
            return false;
        }
        self.sign_in_code_visible = !self.sign_in_code_visible;
        true
    }

    /// Takes one typed byte into the manual authorization-code field.
    pub fn append_sign_in_code_byte(&mut self, byte: u8) -> bool {
        if !self.sign_in_code_entry_active() {
            return false;
        }
        self.manual_code.push(byte);
        true
    }

    /// The address to open for the sign-in on screen.
    #[must_use]
    pub fn sign_in_browser_url(&self) -> Option<&str> {
        if !self.sign_in_entry_active() {
            return None;
        }
        match (&self.sign_in, &self.sign_in_snapshot) {
            (Some(prepared), _) => Some(prepared.display_url()),
            (None, Some(snapshot)) if !snapshot.verification_uri().is_empty() => Some(snapshot.verification_uri()),
            _ => None,
        }
    }

    /// Backs out of the screen the person is on.
    ///
    /// Answers whether the press was the screen's to act on. Backing out of the
    /// root closes the screen; backing out of anything else returns to the root
    /// with the row that opened it highlighted, unless it was opened from
    /// somewhere else, in which case the screen closes.
    pub fn back(&mut self) -> bool {
        if !self.active {
            return false;
        }
        let stage = self.stage;
        if stage == PickerStage::Root {
            self.close();
            return true;
        }

        let parent = match stage {
            PickerStage::SignIn => {
                let parent = self.sign_in_parent;
                self.leave_sign_in();
                parent
            }
            PickerStage::ApiKey => {
                let parent = self.api_key_parent;
                self.leave_api_key(ApiKeyExit::Cancel);
                parent
            }
            _ => PickerParent::Root,
        };
        if parent == PickerParent::Elsewhere {
            self.active = false;
            self.stage = PickerStage::Root;
            self.selection = None;
            return true;
        }

        self.clear_teams();
        self.stage = PickerStage::Root;
        self.selection = returning_row(stage).map(Choice::Action);
        true
    }

    /// Closes the screen, whatever the person was in the middle of.
    pub fn close(&mut self) {
        self.leave_sign_in();
        self.leave_api_key(ApiKeyExit::ScreenReplacement);
        self.clear_teams();
        self.active = false;
        self.stage = PickerStage::Root;
    }

    /// Takes what the person chose, and moves the screen on.
    ///
    /// The two screens that are fields rather than lists answer nothing: what is
    /// typed into them leaves by its own door. A row that is on screen but not
    /// choosable answers nothing either, rather than being chosen anyway.
    pub fn take_choice(&mut self, session: &AuthRuntime) -> Option<Choice> {
        if !self.active || matches!(self.stage, PickerStage::SignIn | PickerStage::ApiKey) {
            return None;
        }
        let chosen = self.selection?;
        if !self.view(session).choice_enabled(chosen) {
            return None;
        }

        match (self.stage, chosen) {
            (PickerStage::Root, Choice::Action(AcquisitionAction::Connections)) => {
                self.open_connections(session);
                return None;
            }
            (PickerStage::Root, Choice::Action(AcquisitionAction::SwitchProvider)) => {
                self.open_provider(session);
                return None;
            }
            (PickerStage::Root, Choice::Action(AcquisitionAction::SwitchCredential)) => {
                self.open_switch_credential(session);
                return None;
            }
            (PickerStage::Root, Choice::Source(_))
            | (PickerStage::Connections, Choice::Action(AcquisitionAction::Login))
            | (PickerStage::Connections, Choice::Action(AcquisitionAction::ChatgptLogin))
            | (PickerStage::Connections, Choice::Action(AcquisitionAction::GrokLogin))
            | (PickerStage::SwitchCredential, Choice::Source(_)) => self.close(),
            _ => {}
        }
        Some(chosen)
    }

    /// Puts the highlight back where opening the team list would have put it.
    fn reset_team_selection(&mut self, session: &AuthRuntime) {
        let view = self.view(session);
        let current = self.query.is_empty().then(|| view.current_team_index()).flatten();
        self.selection = match current {
            Some(index) => Some(Choice::Team(index)),
            None => view.choice_at(0),
        };
    }

    /// Forgets the teams and what was typed to narrow them.
    fn clear_teams(&mut self) {
        self.teams = None;
        self.query.clear();
    }

    /// Stops showing a sign-in, if one was showing.
    ///
    /// The flow itself is the caller's future; what happens here is that the
    /// screen stops claiming there is one.
    fn leave_sign_in(&mut self) {
        if self.stage != PickerStage::SignIn {
            return;
        }
        self.clear_sign_in_code_input();
        self.sign_in = None;
        self.sign_in_snapshot = None;
        self.sign_in_parent = PickerParent::Elsewhere;
    }

    /// Empties the manual authorization-code field, recording that a typed code went away.
    ///
    /// The only way the field is emptied is another screen replacing this one,
    /// so the trace reason is fixed.
    fn clear_sign_in_code_input(&mut self) {
        let typed = self.manual_code.mask_count();
        self.sign_in_code_visible = false;
        self.manual_code.clear();
        if typed > 0 {
            trace_log!(
                self.tracer,
                "auth",
                "authorization code entry cleared reason=screen_replacement bytes={typed}"
            );
        }
    }

    /// Empties the API key field, recording that a typed key went away.
    fn leave_api_key(&mut self, reason: ApiKeyExit) {
        let typed = self.api_key.len();
        self.api_key.clear();
        self.api_key_inline = false;
        self.api_key_parent = PickerParent::Elsewhere;
        if typed > 0 {
            trace_log!(
                self.tracer,
                "auth",
                "api key entry cleared reason={} bytes={typed}",
                reason.label()
            );
        }
    }
}

/// The row on the root screen that opens a given stage.
const fn returning_row(stage: PickerStage) -> Option<AcquisitionAction> {
    match stage {
        PickerStage::Root => None,
        PickerStage::Connections => Some(AcquisitionAction::Connections),
        PickerStage::Provider => Some(AcquisitionAction::SwitchProvider),
        PickerStage::SignIn => Some(AcquisitionAction::Login),
        PickerStage::ApiKey => Some(AcquisitionAction::Setup),
        PickerStage::ChangeTeam => Some(AcquisitionAction::ChangeTeam),
        PickerStage::SwitchCredential => Some(AcquisitionAction::SwitchCredential),
    }
}

#[cfg(test)]
mod tests;
