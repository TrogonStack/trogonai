use crate::base64;
use crate::exit_status::ExitStatus;

/// The body of a `200` answer to `POST /run`.
pub struct RunResponse<'a> {
    pub exit: ExitStatus,
    pub stdout: &'a [u8],
    pub stderr: &'a [u8],
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

impl RunResponse<'_> {
    /// Renders exactly
    /// `{"exit":..,"stdout":..,"stderr":..,"stdout_truncated":..,"stderr_truncated":..}`.
    /// Every value is a fixed word, a base64 string or a bool, so nothing needs escaping.
    pub fn to_json(&self) -> String {
        let stdout = base64::encode(self.stdout);
        let stderr = base64::encode(self.stderr);
        let mut out = String::with_capacity(stdout.len() + stderr.len() + 112);
        out.push_str("{\"exit\":\"");
        out.push_str(self.exit.as_str());
        out.push_str("\",\"stdout\":\"");
        out.push_str(&stdout);
        out.push_str("\",\"stderr\":\"");
        out.push_str(&stderr);
        out.push_str("\",\"stdout_truncated\":");
        out.push_str(bool_word(self.stdout_truncated));
        out.push_str(",\"stderr_truncated\":");
        out.push_str(bool_word(self.stderr_truncated));
        out.push('}');
        out
    }
}

fn bool_word(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

#[cfg(test)]
mod tests;
