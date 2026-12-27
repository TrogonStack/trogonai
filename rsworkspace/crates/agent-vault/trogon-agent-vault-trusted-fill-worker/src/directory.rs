//! Maps an agent's browser session to the DevTools endpoint of its page.

use crate::failure::FillFailure;

/// The longest session id the worker accepts.
const SESSION_MAX_LEN: usize = 128;

/// Finds the DevTools WebSocket URL of the page a session may be driven on.
pub trait BrowserDirectory: Send + Sync {
    fn locate(&self, session: &str) -> Result<String, FillFailure>;
}

/// Builds the URL from a template with one `{session}` placeholder, such as
/// `ws://127.0.0.1:9222/devtools/page/{session}`. The session id is the page's
/// DevTools target id, so a session names exactly one page. A session id may
/// hold only letters, digits, `_` and `-`, so it cannot change the template's
/// host, port or path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateDirectory {
    template: String,
}

/// Why a template was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    #[error("the browser endpoint template must start with ws://")]
    NotWebSocket,
    #[error("the browser endpoint template must contain {{session}} exactly once")]
    Placeholder,
}

impl TemplateDirectory {
    pub fn new(template: impl Into<String>) -> Result<Self, TemplateError> {
        let template = template.into();
        if !template.starts_with("ws://") {
            return Err(TemplateError::NotWebSocket);
        }
        if template.matches("{session}").count() != 1 {
            return Err(TemplateError::Placeholder);
        }
        Ok(Self { template })
    }
}

impl BrowserDirectory for TemplateDirectory {
    fn locate(&self, session: &str) -> Result<String, FillFailure> {
        let valid = !session.is_empty()
            && session.len() <= SESSION_MAX_LEN
            && session
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid {
            return Err(FillFailure::UnknownSession);
        }
        Ok(self.template.replace("{session}", session))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_fills_the_template() {
        let directory = TemplateDirectory::new("ws://127.0.0.1:9222/devtools/page/{session}").unwrap();
        assert_eq!(
            directory.locate("AB12-cd_3").unwrap(),
            "ws://127.0.0.1:9222/devtools/page/AB12-cd_3"
        );
    }

    #[test]
    fn a_session_that_could_change_the_url_is_unknown() {
        let directory = TemplateDirectory::new("ws://127.0.0.1:9222/devtools/page/{session}").unwrap();
        for session in ["", "a/b", "a.b", "..", "a b", "a@evil.com", "a?x", &"a".repeat(129)] {
            assert_eq!(directory.locate(session), Err(FillFailure::UnknownSession), "{session}");
        }
    }

    #[test]
    fn a_template_needs_ws_and_one_placeholder() {
        assert_eq!(
            TemplateDirectory::new("http://h/{session}"),
            Err(TemplateError::NotWebSocket)
        );
        assert_eq!(TemplateDirectory::new("ws://h/page"), Err(TemplateError::Placeholder));
        assert_eq!(
            TemplateDirectory::new("ws://{session}/{session}"),
            Err(TemplateError::Placeholder)
        );
    }
}
