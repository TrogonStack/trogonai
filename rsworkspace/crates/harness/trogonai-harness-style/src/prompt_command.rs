//! One prompt in a new or explicitly named style session.

#[cfg(test)]
mod tests;

use std::error::Error;
use std::io::Write;
use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_host::{LeafName, PrivateStore};
use trogonai_harness_types::{Profile, SessionId};

use crate::{Reply, StyleSession};

const SESSIONS: LeafName = LeafName::from_static(Profile::SESSIONS_DIR);
const MARKER: LeafName = LeafName::from_static("style-session.json");

/// The leading CLI options and the prompt, with no implicit session selection.
pub struct PromptCommand {
    resume: Option<SessionId>,
    print_session_id: bool,
    prompt: String,
}

impl PromptCommand {
    /// Parses arguments after the program name. A bare `--` ends option parsing.
    /// Returns `None` for invalid options, invalid identifiers or an empty prompt.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Option<Self> {
        let mut args = args.into_iter().peekable();
        let mut resume = None;
        let mut print_session_id = false;
        while let Some(flag) = args.peek() {
            match flag.as_str() {
                "--" => {
                    args.next();
                    break;
                }
                "--print-session-id" if !print_session_id => {
                    print_session_id = true;
                    args.next();
                }
                "--resume" if resume.is_none() => {
                    args.next();
                    let id = args.next()?;
                    if matches!(id.as_str(), "--" | "--resume" | "--print-session-id") {
                        return None;
                    }
                    resume = Some(SessionId::new(id).ok()?);
                }
                flag if flag.starts_with("--") => return None,
                _ => break,
            }
        }
        let prompt = args.collect::<Vec<_>>().join(" ");
        if prompt.trim().is_empty() {
            return None;
        }
        Some(Self {
            resume,
            print_session_id,
            prompt,
        })
    }

    /// Opens or loads exactly one session and writes its ID only on request.
    /// Call outside an executor, like the embedded session constructors.
    ///
    /// # Errors
    /// Fails if session ownership cannot be established, the ID cannot be
    /// reported, or the session does not open or finish its prompt.
    pub fn run<T, E>(
        self,
        profile: &PrivateStore,
        style: &str,
        workspace: &Path,
        stderr: &mut dyn Write,
        open: impl FnOnce(Option<&SessionId>) -> Result<StyleSession<T>, E>,
    ) -> Result<Reply, Box<dyn Error>>
    where
        T: HttpTransport + Clone + 'static,
        E: Error + 'static,
    {
        // Loading may rebind a session's workspace. Check before opening it.
        if let Some(id) = &self.resume {
            block_on(async { Binding::new(profile, id, style, workspace).await?.check().await })?;
        }
        let session = open(self.resume.as_ref())?;
        let reply = block_on(async {
            if self.resume.is_none() {
                Binding::new(profile, session.id(), style, workspace)
                    .await?
                    .save()
                    .await?;
            }
            if self.print_session_id {
                writeln!(stderr, "TROGONAI_SESSION_ID={}", session.id().as_str())?;
            }
            Ok::<_, Box<dyn Error>>(session.prompt(&self.prompt).await?)
        });
        session.close();
        reply
    }
}

/// The native store is shared by styles and ordinary sessions. Only the CLI
/// that created a session can opt it into continuation for this workspace.
struct Binding {
    directory: PrivateStore,
    bytes: Vec<u8>,
}

impl Binding {
    async fn new(store: &PrivateStore, id: &SessionId, style: &str, workspace: &Path) -> Result<Self, Box<dyn Error>> {
        let mut directory = store.clone();
        for name in [store.profile_directory(), SESSIONS, LeafName::new(id.as_str())?] {
            directory = directory.existing_child(&name).await?.ok_or("session not found")?;
        }
        let bytes = serde_json::to_vec(&(style, workspace, id))?;
        Ok(Self { directory, bytes })
    }

    async fn save(&self) -> Result<(), Box<dyn Error>> {
        self.directory.replace(&MARKER, &self.bytes).await?;
        Ok(())
    }

    async fn check(&self) -> Result<(), Box<dyn Error>> {
        let mismatch = "session does not belong to this style and workspace";
        let marker = self
            .directory
            .handle()
            .open_child_file(&MARKER)
            .await?
            .ok_or(mismatch)?;
        let stat = marker.stat().await?;
        if !stat.is_private_file()
            || stat.size != self.bytes.len() as u64
            || marker.read_all(self.bytes.len()).await? != self.bytes
        {
            return Err(mismatch.into());
        }
        Ok(())
    }
}
