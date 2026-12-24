//! The teams an account reaches, and which one a session is put in.

use trogonai_harness_host::CancelToken;
use trogonai_harness_types::Credential;
use trogonai_harness_types::config::CredentialSource;

use crate::credential_types::{CredentialError, SelectedCredential};
use crate::session::{Session, is_loopback_e2e_issuer};
use crate::session_store::{SessionStore, StoreError};
use crate::transport::{Authorization, Disposition, Method, OAuthTransport, Request, TransportError};

mod constants;
pub use constants::{
    REMOTE_REVOCATION_WARNING, TEAM_ANSWER_RETRY, TEAM_QUESTION_HEADING, TEAM_QUESTION_NOTICE, TEAMS_ENDPOINT,
};

/// A team a signed-in person can put their session in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Team {
    /// What the team is stored as.
    id: String,
    /// What the team is addressed as.
    slug: String,
    /// What the team is called.
    name: String,
}

impl Team {
    /// A team by the three names it goes by.
    #[must_use]
    pub fn new(id: impl Into<String>, slug: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            slug: slug.into(),
            name: name.into(),
        }
    }

    /// What the team is stored as.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// What the team is addressed as.
    #[must_use]
    pub fn slug(&self) -> &str {
        &self.slug
    }

    /// What the team is called.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether this team is the one a session already names.
    ///
    /// A session records whichever of the two it was given, so both have to
    /// answer.
    #[must_use]
    pub fn is_named_by(&self, current: &str) -> bool {
        self.id == current || self.slug == current
    }
}

/// Why a team list could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the response is not a list of teams")]
pub struct MalformedTeamsError;

/// Why the teams an account reaches could not be read.
#[derive(Debug, thiserror::Error)]
pub enum TeamsError {
    /// Nobody is signed in on this machine.
    #[error("nobody is signed in")]
    NoSession,
    /// The stored session could not be locked or read.
    #[error(transparent)]
    Session(#[from] StoreError),
    /// The session had expired and renewing it did not work.
    #[error(transparent)]
    Renewal(#[from] CredentialError),
    /// The request never produced a response.
    #[error(transparent)]
    Request(#[from] TransportError),
    /// The endpoint refused to answer with the account's teams.
    #[error("the teams endpoint refused the request")]
    Refused,
    /// The response is not a list of teams.
    #[error(transparent)]
    Malformed(#[from] MalformedTeamsError),
}

/// Reads the teams the account behind this token reaches.
///
/// Here it is one request through the one seam, which is also what makes it testable without a
/// network.
///
/// # Errors
///
/// [`TeamsError`] when the request failed, was refused, or answered with
/// something that is not a list of teams.
pub async fn fetch_teams(
    transport: &dyn OAuthTransport,
    access_token: &Credential,
    issuer_url: &str,
) -> Result<Vec<Team>, TeamsError> {
    let e2e_endpoint = is_loopback_e2e_issuer(issuer_url).then(|| format!("{issuer_url}/v2/teams"));
    let endpoint = e2e_endpoint.as_deref().unwrap_or(TEAMS_ENDPOINT);

    let response = transport
        .execute(Request {
            method: Method::Get,
            url: endpoint,
            payload: None,
            authorization: Some(Authorization::Bearer(access_token)),
            deadline: None,
        })
        .await?;
    if response.disposition() != Disposition::Accepted {
        return Err(TeamsError::Refused);
    }
    let body = response.into_body();
    Ok(parse_teams(body.expose_text())?)
}

/// The team a session was put in.
///
/// Two names rather than three, because this is what gets written to the session
/// file and a session addresses a team by id or by slug. What the team is called
/// is for the person choosing, and the choosing is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedTeam {
    id: String,
    slug: String,
}

impl SelectedTeam {
    /// The team by the two names a session records it under.
    #[must_use]
    pub fn new(id: impl Into<String>, slug: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            slug: slug.into(),
        }
    }

    /// What the team is stored as.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// What the team is addressed as.
    #[must_use]
    pub fn slug(&self) -> &str {
        &self.slug
    }
}

/// What signing out left behind.
///
/// The three answers are separate because they fail separately: the session can
/// be gone from this machine while the write recording that is not durable, and
/// either can be true while the token is still live on the other end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogoutResult {
    /// Whether there was a session here and it is gone.
    pub session_deleted: bool,
    /// Whether the removal is not yet guaranteed to survive a crash.
    pub local_durability_failed: bool,
    /// Whether the token is still usable from somewhere else.
    pub remote_revocation_failed: bool,
}

/// Reads the teams out of the body the teams endpoint answered with.
///
/// An entry that does not name both an id and a slug is skipped rather than
/// failing the list, because a team the runtime cannot address is a team the runtime cannot offer
/// and the rest of the account is still reachable. A team with no name is shown
/// by its slug, which is the name a person typed to make it.
pub fn parse_teams(body: &str) -> Result<Vec<Team>, MalformedTeamsError> {
    let document: serde_json::Value = serde_json::from_str(body).map_err(|_| MalformedTeamsError)?;
    let entries = document
        .as_object()
        .and_then(|object| object.get("teams"))
        .and_then(serde_json::Value::as_array)
        .ok_or(MalformedTeamsError)?;

    Ok(entries
        .iter()
        .filter_map(|entry| {
            let entry = entry.as_object()?;
            let id = entry.get("id")?.as_str()?;
            let slug = entry.get("slug")?.as_str()?;
            let name = entry
                .get("name")
                .and_then(serde_json::Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(slug);
            Some(Team::new(id, slug, name))
        })
        .collect())
}

/// Which row a team picker starts on.
///
/// A session that already names a team starts on that team, wherever it moved to
/// in the list. One that names a team the account no longer reaches starts at
/// the top rather than at nothing, because there is still a choice to make.
#[must_use]
pub fn default_team_index(teams: &[Team], current: Option<&str>) -> usize {
    let Some(current) = current else {
        return 0;
    };
    teams.iter().position(|team| team.is_named_by(current)).unwrap_or(0)
}

/// Whether a person has to be asked which team, and where the asking starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamChoice {
    /// The account reaches no team, so there is nothing to choose.
    Nothing,
    /// The account reaches exactly one, so that is the choice.
    Only(usize),
    /// The person has to be asked, starting from this row.
    Ask(usize),
}

/// What choosing a team amounts to for this list.
///
/// Whether to ask is decided before how to ask, so a terminal that cannot draw a picker changes
/// how the question is put and never whether there is one.
#[must_use]
pub fn team_choice(teams: &[Team], current: Option<&str>) -> TeamChoice {
    match teams.len() {
        0 => TeamChoice::Nothing,
        1 => TeamChoice::Only(0),
        _ => TeamChoice::Ask(default_team_index(teams, current)),
    }
}

/// What a person typed at the team prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamAnswer {
    /// Nothing was typed, so the row the prompt offered stands.
    Offered,
    /// This row, counting from zero.
    Chosen(usize),
    /// Something that is not a number on the list, so the question stands.
    NotOnTheList,
}

/// Reads one typed answer to the team prompt.
///
/// The list is numbered from one because that is how it is printed, so the row
/// is one less than the number. Anything that is not a listed number is one
/// answer rather than two: a person who typed a word and a person who typed `9`
/// against a list of three are both told the same thing.
#[must_use]
pub fn team_answer(line: &str, count: usize) -> TeamAnswer {
    let typed = line.trim_matches([' ', '\t', '\r', '\n']);
    if typed.is_empty() {
        return TeamAnswer::Offered;
    }
    if !typed.bytes().all(|byte| byte.is_ascii_digit()) {
        return TeamAnswer::NotOnTheList;
    }
    match typed.parse::<usize>() {
        Ok(number) if (1..=count).contains(&number) => TeamAnswer::Chosen(number - 1),
        Ok(_) | Err(_) => TeamAnswer::NotOnTheList,
    }
}

/// A signed-in session and the teams the account behind it reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamSelection {
    session: Session,
    teams: Vec<Team>,
}

/// Whether a proposed team credential can reach AI Gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamValidationResult {
    /// The candidate credential produced a usable catalog.
    Accepted,
    /// The candidate was missing, refused, or produced nothing usable.
    Rejected,
}

/// Checks a proposed team credential before it is written to the session store.
pub trait TeamValidator {
    /// Whether the candidate may be committed.
    fn validate(&self, candidate: &SelectedCredential) -> TeamValidationResult;
}

/// Why [`validate_and_select_team`] could not commit a team choice.
#[derive(Debug, thiserror::Error)]
pub enum ValidateAndSelectTeamError {
    /// The proposed team could not reach an authenticated gateway catalog.
    #[error("selected team could not access AI Gateway")]
    ValidationFailed,
    /// The chosen position is past the end of the list or the session changed.
    #[error(transparent)]
    Change(#[from] TeamChangeError),
}

/// Why a team could not be chosen.
#[derive(Debug, thiserror::Error)]
pub enum TeamChangeError {
    /// The chosen position is past the end of the list.
    #[error("there is no team at that position")]
    InvalidSelection,
    /// The stored session is no longer the one the list was read for.
    #[error("the signed-in session changed while the team was being chosen")]
    SessionChanged,
    /// The session file could not be locked, read or written.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl TeamSelection {
    /// A session and the teams it can be put in.
    #[must_use]
    pub const fn new(session: Session, teams: Vec<Team>) -> Self {
        Self { session, teams }
    }

    /// The session the teams are being offered to.
    #[must_use]
    pub const fn session(&self) -> &Session {
        &self.session
    }

    /// The teams on offer.
    #[must_use]
    pub fn teams(&self) -> &[Team] {
        &self.teams
    }

    /// The team the session is in now, by whichever name it records.
    ///
    /// The id wins over the slug, matching how a request is addressed: a slug
    /// is renamed and an id is not.
    #[must_use]
    pub fn current_team(&self) -> Option<&str> {
        self.session.team_id.as_deref().or(self.session.team_slug.as_deref())
    }

    /// Takes the session out of a completed selection without changing its
    /// team.
    #[must_use]
    pub fn into_session(self) -> Session {
        self.session
    }

    /// Puts a newly granted session in the team at this position before its
    /// first save.
    ///
    /// The command-line login flow writes its session once, after the team
    /// question. Changing an existing session remains [`Self::select`], which
    /// re-reads under the store lock before it writes.
    ///
    /// # Errors
    ///
    /// [`TeamChangeError::InvalidSelection`] when the position names no team.
    pub fn select_for_new_session(mut self, index: usize) -> Result<(Session, SelectedTeam), TeamChangeError> {
        let chosen = self.teams.get(index).ok_or(TeamChangeError::InvalidSelection)?;
        self.session.team_id = Some(chosen.id().to_owned());
        self.session.team_slug = Some(chosen.slug().to_owned());
        Ok((self.session, SelectedTeam::new(chosen.id(), chosen.slug())))
    }

    /// Builds a candidate credential for gateway validation without changing
    /// the durable session.
    ///
    /// # Errors
    ///
    /// [`TeamChangeError::InvalidSelection`] when the position names no team.
    pub fn validation_credential(&self, index: usize) -> Result<SelectedCredential, TeamChangeError> {
        let chosen = self.teams.get(index).ok_or(TeamChangeError::InvalidSelection)?;
        Ok(SelectedCredential {
            token: self.session.access_token.clone(),
            source: CredentialSource::TrogonaiLogin,
            account_id: None,
            team_id: Some(chosen.id().to_owned()),
            team_slug: Some(chosen.slug().to_owned()),
            refresh_after: None,
        })
    }

    /// Puts the session in the team at this position.
    ///
    /// The write happens under the session lock and against a fresh reading of
    /// the file, and is abandoned when that reading is a different grant than
    /// the list of teams was read for. Somebody who signed in again while the
    /// list was on screen was offered the teams of an account they are no
    /// longer using, and writing one of them onto the new session would put it
    /// somewhere nobody chose.
    ///
    /// # Errors
    ///
    /// [`TeamChangeError`] when the position names no team, when the stored
    /// session changed underneath, or when the file could not be written.
    pub async fn select(
        &self,
        sessions: &SessionStore,
        index: usize,
        cancel: &CancelToken,
    ) -> Result<SelectedTeam, TeamChangeError> {
        let chosen = self.teams.get(index).ok_or(TeamChangeError::InvalidSelection)?;

        let mutation = sessions
            .begin_existing(cancel)
            .await?
            .ok_or(TeamChangeError::SessionChanged)?;
        let mut current = mutation.load().await?.ok_or(TeamChangeError::SessionChanged)?;
        if !current.same_credentials(&self.session) {
            return Err(TeamChangeError::SessionChanged);
        }

        current.team_id = Some(chosen.id().to_owned());
        current.team_slug = Some(chosen.slug().to_owned());
        mutation.save(&current).await?;
        Ok(SelectedTeam::new(chosen.id(), chosen.slug()))
    }
}

/// Validates a team choice, then writes it to the session store.
///
/// # Errors
///
/// [`ValidateAndSelectTeamError`] when validation fails or the store refuses
/// the write.
pub async fn validate_and_select_team(
    selection: &TeamSelection,
    index: usize,
    validator: &dyn TeamValidator,
    sessions: &SessionStore,
    cancel: &CancelToken,
) -> Result<SelectedTeam, ValidateAndSelectTeamError> {
    let candidate = selection.validation_credential(index)?;
    if validator.validate(&candidate) != TeamValidationResult::Accepted {
        return Err(ValidateAndSelectTeamError::ValidationFailed);
    }
    selection
        .select(sessions, index, cancel)
        .await
        .map_err(ValidateAndSelectTeamError::Change)
}
