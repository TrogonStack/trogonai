use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ProcessStdin {
    Closed,
    Open,
}

/// The toolbox exposes both shell sessions and commands as processes.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub(crate) enum SessionCommand<'a> {
    Session,
    Exec {
        session_id: &'a str,
        shell_command: &'a str,
        stdin: ProcessStdin,
    },
}
