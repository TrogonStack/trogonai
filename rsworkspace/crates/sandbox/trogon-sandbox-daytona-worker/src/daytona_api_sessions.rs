//! The toolbox calls that run a command in a session and feed it input, and the file call that sets an owner.

use reqwest::Method;

use crate::daytona_api_sessions_wire::SessionInputWire;
use crate::safe_id::safe_id;
use crate::session_command::{ProcessStdin, SessionCommand};
use crate::session_command_reply::SessionCommandReply;
use crate::{DaytonaApi, DaytonaApiError};

impl DaytonaApi {
    pub(crate) async fn create_session(&self, id: &str) -> Result<String, DaytonaApiError> {
        let call = self.toolbox(Method::POST, id, "processes").await?;
        let bytes = Self::send(call.json(&SessionCommand::Session)).await?;
        let reply: SessionCommandReply = Self::parse(&bytes)?;
        safe_id(&reply.id, "session process id")?;
        Ok(reply.id)
    }

    pub(crate) async fn start_session_command(
        &self,
        id: &str,
        session_id: &str,
        command: &str,
        stdin: ProcessStdin,
    ) -> Result<String, DaytonaApiError> {
        safe_id(session_id, "session id")?;
        let call = self.toolbox(Method::POST, id, "processes").await?;
        let bytes = Self::send(call.json(&SessionCommand::Exec {
            session_id,
            shell_command: command,
            stdin,
        }))
        .await?;
        let reply: SessionCommandReply = Self::parse(&bytes)?;
        safe_id(&reply.id, "command id")?;
        Ok(reply.id)
    }

    /// Each control frame and each base64 stdin chunk occupies exactly one line.
    pub(crate) async fn send_session_input(
        &self,
        id: &str,
        command_id: &str,
        data: &str,
    ) -> Result<(), DaytonaApiError> {
        safe_id(command_id, "command id")?;
        let call = self
            .toolbox(Method::POST, id, &format!("processes/{command_id}/stdin"))
            .await?;
        Self::send(call.json(&SessionInputWire {
            data: format!("{data}\n"),
        }))
        .await
        .map(|_| ())
    }

    /// Deletes the session; one that is already gone is not an error.
    pub(crate) async fn delete_session(&self, id: &str, session_id: &str) -> Result<(), DaytonaApiError> {
        safe_id(session_id, "session id")?;
        let call = self
            .toolbox(Method::DELETE, id, &format!("processes/{session_id}"))
            .await?;
        match Self::send(call).await {
            Ok(_) | Err(DaytonaApiError::NotFound(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Sets the mode of `path` and hands it to `owner` and `group`.
    pub(crate) async fn set_permissions_owned(
        &self,
        id: &str,
        path: &str,
        mode: u32,
        owner: &str,
        group: Option<&str>,
    ) -> Result<(), DaytonaApiError> {
        let call = self.toolbox(Method::POST, id, "files/permissions").await?;
        let mut query = vec![
            ("path", path.to_owned()),
            ("mode", format!("{mode:o}")),
            ("owner", owner.to_owned()),
        ];
        if let Some(group) = group {
            query.push(("group", group.to_owned()));
        }
        Self::send(call.query(&query)).await.map(|_| ())
    }
}
