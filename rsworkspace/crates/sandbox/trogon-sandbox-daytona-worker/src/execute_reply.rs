/// The terminal exit code and complete merged stdout and stderr of a toolbox process.
#[derive(Debug, Clone)]
pub struct ExecuteReply {
    pub exit_code: i32,
    pub result: String,
}
