//! The usage check each arm does first (`rest.len() != 0` -> `usage: trogonai login\n`, and so on) lives in [`crate::surface::run::dispatch_login`] and its `dispatch_logout`/`dispatch_teams` siblings instead of here: these functions are a lower-level composition a production `RunDeps.run_login` (and `run_logout`, `run_teams`) wraps, and have no `Command` to check against.
//!
//! [`DialogueSeam`] is the slice of `RunDeps` these arms write through and
//! read a line from; [`crate::entry::provider_auth::ActivationDialogue`] and
//! `StdioActivationDialogue` implement it over the real thing. [`ArmOutcome`]
//! stands in for the two arms of `RunResult` these arms can produce; callers
//! map it to `RunResult` themselves rather than take it directly, since a
//! caller like `run_login` in `entry/provider_auth.rs` folds a failure here
//! into a provider-login-specific error instead.

mod constants;

use std::fmt;
use std::io;
use std::num::NonZeroUsize;
use std::time::Duration;

use constants::{
    LOGIN_ACCESS_DENIED, LOGIN_EXPIRED, LOGIN_FAILED, TEAMS_ACCESS_DENIED, TEAMS_FAILED, TEAMS_NO_SESSION,
    TEAMS_NO_TEAM_SELECTED, TEAMS_REQUEST_FAILED, TEAMS_SESSION_CHANGED,
};
use trogonai_harness_auth::{
    BrowserPrompt, CredentialError, CredentialResolver, GrantError, OAuthError, OAuthTransport, PollError, PollSeams,
    PrepareError, REMOTE_REVOCATION_WARNING, SessionStore, SignIn, SignInError, TEAM_ANSWER_RETRY,
    TEAM_QUESTION_HEADING, TEAM_QUESTION_NOTICE, Team, TeamAnswer, TeamChangeError, TeamChoice, TeamCursor,
    TeamPickerKey, TeamPress, TeamSelection, TeamsError, escape_sequence_complete, logout, team_answer, team_choice,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput};
use trogonai_harness_host::terminal_mode::{TerminalMode, TerminalModeError};

/// Where the login, logout and teams arms send text and read a typed answer.
///
/// See the module documentation for why this exists instead of `RunDeps`.
pub trait DialogueSeam {
    /// Writes to what a person sees.
    fn write_stdout(&mut self, text: &str) -> io::Result<()>;
    /// Writes to where an error is reported.
    fn write_stderr(&mut self, text: &str) -> io::Result<()>;
    /// Reads one line typed at a prompt, without its trailing newline, or
    /// `None` at end of input.
    fn read_line(&mut self) -> io::Result<Option<String>>;
}

/// Why a sign-in stopped without saving a session.
///
/// [`run_sign_in`] does the same: the one writer is `writeProviderLoginFailure` on the provider-activation path, or [`run_login`] when that layer is not in the way.
#[derive(Debug)]
pub enum SignInAbort {
    /// Preparing the device-code request failed.
    Prepare(PrepareError),
    /// Waiting for the person to finish signing in failed.
    Wait(SignInError),
    /// The person did not pick a team from the list.
    InvalidTeamSelection,
    /// The chosen team could not be written into the new session.
    TeamChange(TeamChangeError),
}

impl SignInAbort {
    /// The sentence [`run_login`] prints when it is the only writer.
    #[must_use]
    pub fn message(&self) -> &'static str {
        match self {
            Self::Prepare(error) => prepare_error_message(error),
            Self::Wait(error) => sign_in_failure_message(error),
            Self::InvalidTeamSelection => LOGIN_FAILED,
            Self::TeamChange(error) => team_change_login_message(error),
        }
    }
}

/// What [`run_sign_in`] came to, before anyone prints it.
#[derive(Debug)]
pub enum SignInFinish {
    /// The session was saved.
    Saved,
    /// The flow stopped; nobody has written the failure yet.
    Aborted(SignInAbort),
}

/// What one of these arms came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmOutcome {
    /// The command was handled, and its exit code should say so.
    HandledSuccess,
    /// The command was handled, but something about it failed.
    HandledFailure,
}

/// What an [`OAuthError`] is told to a person signing in as.
fn oauth_login_message(error: &OAuthError) -> &'static str {
    match error {
        OAuthError::AccessDenied => LOGIN_ACCESS_DENIED,
        OAuthError::ExpiredToken => LOGIN_EXPIRED,
        _ => LOGIN_FAILED,
    }
}

/// What a failure to prepare a sign-in is told to a person as.
fn prepare_error_message(error: &PrepareError) -> &'static str {
    match error {
        PrepareError::OAuth(oauth) => oauth_login_message(oauth),
        PrepareError::Issuer(_) => LOGIN_FAILED,
    }
}

/// What a failed wait for a sign-in is told to a person as.
fn sign_in_failure_message(error: &SignInError) -> &'static str {
    match error {
        SignInError::Grant(GrantError::OAuth(oauth)) | SignInError::Poll(PollError::OAuth(oauth)) => {
            oauth_login_message(oauth)
        }
        SignInError::Poll(PollError::TimedOut) => LOGIN_EXPIRED,
        SignInError::Cancelled
        | SignInError::Poll(PollError::Cancelled)
        | SignInError::Grant(GrantError::NoRefreshToken)
        | SignInError::Store(_) => LOGIN_FAILED,
    }
}

/// What a team could not be chosen for a fresh sign-in is told as.
const fn team_change_login_message(_error: &TeamChangeError) -> &'static str {
    LOGIN_FAILED
}

/// What an [`OAuthError`] met while renewing a session for `trogonai-agent teams` is told
/// as.
fn oauth_teams_message(error: &OAuthError) -> &'static str {
    match error {
        OAuthError::AccessDenied => TEAMS_ACCESS_DENIED,
        _ => TEAMS_FAILED,
    }
}

/// What a failure to read the teams a session reaches is told to a person
/// as.
fn teams_error_message(error: &TeamsError) -> &'static str {
    match error {
        TeamsError::NoSession => TEAMS_NO_SESSION,
        TeamsError::Refused => TEAMS_REQUEST_FAILED,
        TeamsError::Renewal(CredentialError::OAuth(oauth)) => oauth_teams_message(oauth),
        TeamsError::Session(_) | TeamsError::Renewal(_) | TeamsError::Request(_) | TeamsError::Malformed(_) => {
            TEAMS_FAILED
        }
    }
}

/// What a failure to put a session in a chosen team is told to a person as.
fn team_change_error_message(error: &TeamChangeError) -> &'static str {
    match error {
        TeamChangeError::SessionChanged => TEAMS_SESSION_CHANGED,
        TeamChangeError::InvalidSelection => TEAMS_NO_TEAM_SELECTED,
        TeamChangeError::Store(_) => TEAMS_FAILED,
    }
}

/// Which team row the person chose, if any.
#[derive(Debug)]
pub(crate) enum TeamRowError {
    /// The prompt ran out of input before a row was chosen.
    InvalidSelection,
    /// The terminal could not be read.
    Io(io::Error),
}

/// The row in `selection.teams()` a session should be put in, decided but
/// not yet written down.
pub(crate) fn team_row(
    dialogue: &mut dyn DialogueSeam,
    selection: &TeamSelection,
    terminal_mode: &dyn TerminalMode,
    terminal_input: &dyn TerminalInput,
) -> Result<Option<usize>, TeamRowError> {
    match team_choice(selection.teams(), selection.current_team()) {
        TeamChoice::Nothing => Ok(None),
        TeamChoice::Only(index) => Ok(Some(index)),
        TeamChoice::Ask(default_index) => match terminal_mode.ensure_interactive() {
            Ok(()) => select_team_interactive(
                dialogue,
                terminal_mode,
                terminal_input,
                selection.teams(),
                default_index,
            )
            .map(Some),
            Err(TerminalModeError::NotATerminal | TerminalModeError::Unsupported) => {
                ask_team_index(dialogue, selection.teams(), default_index).map(Some)
            }
            Err(error) => Err(TeamRowError::Io(terminal_error(error))),
        },
    }
}

/// Asks, through a numbered line, which team on the list a person means.
///
/// Always used here in place of `selectTeamInteractive`'s raw-mode arrow-key picker; see the module documentation for why.
fn ask_team_index(
    dialogue: &mut dyn DialogueSeam,
    teams: &[Team],
    default_index: usize,
) -> Result<usize, TeamRowError> {
    dialogue.write_stdout(TEAM_QUESTION_HEADING).map_err(TeamRowError::Io)?;
    dialogue.write_stdout(TEAM_QUESTION_NOTICE).map_err(TeamRowError::Io)?;
    for (index, team) in teams.iter().enumerate() {
        let marker = if index == default_index { " (default)" } else { "" };
        write_stdout_fmt(
            dialogue,
            format_args!("  {}. {} ({}){marker}\n", index + 1, team.name(), team.slug(),),
        )
        .map_err(TeamRowError::Io)?;
    }

    loop {
        write_stdout_fmt(dialogue, format_args!("Team [{}]: ", default_index + 1)).map_err(TeamRowError::Io)?;
        let Some(line) = dialogue.read_line().map_err(TeamRowError::Io)? else {
            return Err(TeamRowError::InvalidSelection);
        };
        match team_answer(&line, teams.len()) {
            TeamAnswer::Offered => return Ok(default_index),
            TeamAnswer::Chosen(index) => return Ok(index),
            TeamAnswer::NotOnTheList => dialogue.write_stdout(TEAM_ANSWER_RETRY).map_err(TeamRowError::Io)?,
        }
    }
}

fn select_team_interactive(
    dialogue: &mut dyn DialogueSeam,
    terminal_mode: &dyn TerminalMode,
    terminal_input: &dyn TerminalInput,
    teams: &[Team],
    default_index: usize,
) -> Result<usize, TeamRowError> {
    let _raw = terminal_mode
        .enter_raw_flushing()
        .map_err(terminal_error)
        .map_err(TeamRowError::Io)?;
    dialogue.write_stdout(TEAM_QUESTION_HEADING).map_err(TeamRowError::Io)?;
    dialogue.write_stdout(TEAM_QUESTION_NOTICE).map_err(TeamRowError::Io)?;

    let count = NonZeroUsize::new(teams.len()).ok_or_else(|| {
        TeamRowError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "an empty team list has no picker",
        ))
    })?;
    let mut cursor = TeamCursor::new(count, default_index);
    let mut first_render = true;
    render_team_picker(dialogue, teams, cursor.selected(), default_index, &mut first_render)
        .map_err(TeamRowError::Io)?;

    loop {
        match cursor.press(read_team_picker_key(terminal_input).map_err(TeamRowError::Io)?) {
            TeamPress::Moved => {
                render_team_picker(dialogue, teams, cursor.selected(), default_index, &mut first_render)
                    .map_err(TeamRowError::Io)?
            }
            TeamPress::Chose(index) => return Ok(index),
            TeamPress::Cancelled => return Err(TeamRowError::InvalidSelection),
            TeamPress::Ignored => {}
        }
    }
}

fn render_team_picker(
    dialogue: &mut dyn DialogueSeam,
    teams: &[Team],
    selected: usize,
    default_index: usize,
    first_render: &mut bool,
) -> io::Result<()> {
    if !*first_render {
        write_stdout_fmt(dialogue, format_args!("\x1b[{}A\r", teams.len()))?;
    }
    for (index, team) in teams.iter().enumerate() {
        let prefix = if index == selected { "  › " } else { "    " };
        let marker = if index == default_index { " (current)" } else { "" };
        write_stdout_fmt(
            dialogue,
            format_args!(
                "\x1b[2K{prefix}{}. {} ({}){marker}\n",
                index + 1,
                team.name(),
                team.slug(),
            ),
        )?;
    }
    *first_render = false;
    Ok(())
}

fn read_team_picker_key(terminal: &dyn TerminalInput) -> io::Result<TeamPickerKey> {
    let mut bytes = [0u8; 8];
    let first = terminal.read(&mut bytes[..1]).map_err(terminal_input_error)?;
    if first == 0 {
        return Ok(TeamPickerKey::Ignored);
    }

    let mut len = first;
    if bytes[0] == 0x1b {
        while len < bytes.len() && !escape_sequence_complete(&bytes[..len]) {
            let poll = terminal
                .poll_input(PollTimeout::Until(Duration::from_millis(25)))
                .map_err(terminal_input_error)?;
            if !poll.is_readable() {
                break;
            }
            let read = terminal.read(&mut bytes[len..=len]).map_err(terminal_input_error)?;
            if read == 0 {
                break;
            }
            len += read;
        }
    }
    Ok(TeamPickerKey::of(&bytes[..len]))
}

fn terminal_error(error: TerminalModeError) -> io::Error {
    io::Error::other(error)
}

fn terminal_input_error(error: trogonai_harness_host::terminal_input::TerminalInputError) -> io::Error {
    io::Error::other(error)
}

fn write_stdout_fmt(dialogue: &mut dyn DialogueSeam, arguments: fmt::Arguments<'_>) -> io::Result<()> {
    let mut text = String::new();
    fmt::write(&mut text, arguments).map_err(io::Error::other)?;
    if text.len() > 512 {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "formatted login output exceeds 512 bytes",
        ));
    }
    dialogue.write_stdout(&text)
}

/// Signs in to Vercel and asks which team when there is a choice.
///
/// Failures are returned rather than printed, matching `runLogin` returning an error for `writeProviderLoginFailure` to report once.
pub async fn run_sign_in(
    dialogue: &mut dyn DialogueSeam,
    sign_in: &SignIn<'_>,
    cancel: &CancelToken,
    browser_offered: bool,
    seams: &PollSeams<'_>,
    terminal_mode: &dyn TerminalMode,
    terminal_input: &dyn TerminalInput,
) -> io::Result<SignInFinish> {
    let prepared = match sign_in.prepare().await {
        Ok(prepared) => prepared,
        Err(error) => return Ok(SignInFinish::Aborted(SignInAbort::Prepare(error))),
    };

    dialogue.write_stdout(&format!(
        "Open {}\nCode: {}\n\n",
        prepared.display_url(),
        prepared.device().user_code
    ))?;

    let mut prompt = BrowserPrompt::new(prepared.display_url(), browser_offered);
    dialogue.write_stdout(prompt.waiting_message())?;

    let selection = match sign_in.wait(&prepared, &mut prompt, seams).await {
        Ok(selection) => selection,
        Err(error) => return Ok(SignInFinish::Aborted(SignInAbort::Wait(error))),
    };

    let session = match team_row(dialogue, &selection, terminal_mode, terminal_input) {
        Ok(Some(index)) => match selection.select_for_new_session(index) {
            Ok((session, _selected)) => session,
            Err(error) => {
                return Ok(SignInFinish::Aborted(SignInAbort::TeamChange(error)));
            }
        },
        Ok(None) => selection.into_session(),
        Err(TeamRowError::InvalidSelection) => {
            return Ok(SignInFinish::Aborted(SignInAbort::InvalidTeamSelection));
        }
        Err(TeamRowError::Io(error)) => return Err(error),
    };
    if let Err(error) = sign_in.save(&session, cancel).await {
        return Ok(SignInFinish::Aborted(SignInAbort::Wait(SignInError::Store(error))));
    }

    Ok(SignInFinish::Saved)
}

/// Signs in to Vercel, asks which team when there is a choice, and prints
/// what `trogonai-agent login` prints when used on its own.
pub async fn run_login(
    dialogue: &mut dyn DialogueSeam,
    sign_in: &SignIn<'_>,
    cancel: &CancelToken,
    browser_offered: bool,
    seams: &PollSeams<'_>,
    terminal_mode: &dyn TerminalMode,
    terminal_input: &dyn TerminalInput,
) -> io::Result<ArmOutcome> {
    let finish = run_sign_in(
        dialogue,
        sign_in,
        cancel,
        browser_offered,
        seams,
        terminal_mode,
        terminal_input,
    )
    .await?;
    match finish {
        SignInFinish::Saved => {
            dialogue.write_stdout("Signed in to Vercel.\n")?;
            dialogue
                .write_stdout("AI Gateway access may still require billing or API setup for the selected account.\n")?;
            Ok(ArmOutcome::HandledSuccess)
        }
        SignInFinish::Aborted(abort) => {
            dialogue.write_stderr(abort.message())?;
            Ok(ArmOutcome::HandledFailure)
        }
    }
}

/// Signs out of trogonai, and prints what `trogonai-agent logout` prints.
pub async fn run_logout(
    dialogue: &mut dyn DialogueSeam,
    sessions: &SessionStore,
    transport: &dyn OAuthTransport,
    cancel: &CancelToken,
) -> io::Result<ArmOutcome> {
    match logout(sessions, transport, cancel).await {
        Ok(result) => report_logout(dialogue, result),
        Err(_) => {
            dialogue.write_stderr("trogonai-agent logout: failed to durably remove saved Trogonai login\n")?;
            Ok(ArmOutcome::HandledFailure)
        }
    }
}

/// Prints what a completed [`trogonai_harness_auth::logout`] came to, and says whether
/// that counts as a failure.
///
/// Split out from [`run_logout`] so the four combinations of
/// [`trogonai_harness_auth::LogoutResult`]'s booleans can be pinned directly, without
/// having to fault-inject a session store to reach the durability-failed
/// one.
fn report_logout(
    dialogue: &mut dyn DialogueSeam,
    result: trogonai_harness_auth::LogoutResult,
) -> io::Result<ArmOutcome> {
    if result.local_durability_failed {
        dialogue.write_stderr("trogonai-agent logout: failed to durably remove saved Trogonai login\n")?;
    } else if result.session_deleted {
        dialogue.write_stdout("Signed out of trogonai.\n")?;
    } else {
        dialogue.write_stdout("No trogonai-agent login session found.\n")?;
    }

    if result.remote_revocation_failed {
        dialogue.write_stderr(REMOTE_REVOCATION_WARNING)?;
        dialogue.write_stderr("\n")?;
    }

    if result.local_durability_failed {
        Ok(ArmOutcome::HandledFailure)
    } else {
        Ok(ArmOutcome::HandledSuccess)
    }
}

/// Puts the signed-in session in a different team, and prints what `trogonai
/// teams` prints.
pub async fn run_teams(
    dialogue: &mut dyn DialogueSeam,
    resolver: &CredentialResolver<'_>,
    sessions: &SessionStore,
    cancel: &CancelToken,
    terminal_mode: &dyn TerminalMode,
    terminal_input: &dyn TerminalInput,
) -> io::Result<ArmOutcome> {
    let selection = match resolver.team_selection(cancel).await {
        Ok(selection) => selection,
        Err(error) => {
            dialogue.write_stderr(teams_error_message(&error))?;
            return Ok(ArmOutcome::HandledFailure);
        }
    };

    let index = match team_row(dialogue, &selection, terminal_mode, terminal_input) {
        Ok(Some(index)) => index,
        Ok(None) => {
            dialogue.write_stderr(TEAMS_FAILED)?;
            return Ok(ArmOutcome::HandledFailure);
        }
        Err(TeamRowError::InvalidSelection) => {
            dialogue.write_stderr(TEAMS_NO_TEAM_SELECTED)?;
            return Ok(ArmOutcome::HandledFailure);
        }
        Err(TeamRowError::Io(error)) => return Err(error),
    };

    let team = &selection.teams()[index];
    let name = team.name().to_owned();
    let slug = team.slug().to_owned();
    if let Err(error) = selection.select(sessions, index, cancel).await {
        dialogue.write_stderr(team_change_error_message(&error))?;
        return Ok(ArmOutcome::HandledFailure);
    }

    write_stdout_fmt(dialogue, format_args!("Selected Vercel team: {name} ({slug}).\n"))?;
    Ok(ArmOutcome::HandledSuccess)
}

#[cfg(test)]
mod tests;
