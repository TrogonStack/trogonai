use serde::{Deserialize, Serialize};

use crate::{LeaseId, Port};

/// One HTTP exchange with an application on a declared guest loopback port.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct GuestPreviewRequest {
    pub lease_id: LeaseId,
    pub port: Port,
    pub method: String,
    pub path_and_query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl GuestPreviewRequest {
    // A JSON byte array can take four wire bytes per input byte. Leave room for the
    // signed headers and the rest of the envelope under the default NATS payload cap.
    pub const MAX_BODY_BYTES: usize = 192 * 1024;
    pub const MAX_HEADER_BYTES: usize = 16 * 1024;
    pub const MAX_HEADERS: usize = 64;
    pub const MAX_PATH_BYTES: usize = 8 * 1024;

    /// Validate the application namespace before passing the original encoded path upstream.
    pub fn allows_application_path(raw: &str) -> bool {
        if raw.len() > Self::MAX_PATH_BYTES || raw.contains(['?', '#']) {
            return false;
        }
        let mut path = raw.as_bytes().to_vec();
        for _ in 0..=4 {
            if !path.starts_with(b"/")
                || path.starts_with(b"//")
                || path.iter().any(|&b| b == b'\\' || b.is_ascii_control())
                || path.split(|&b| b == b'/').any(|part| part == b"." || part == b"..")
                || path[1..].split(|&b| matches!(b, b'/' | b'?' | b'#')).next() == Some(b"_sandbox")
            {
                return false;
            }
            let next: std::borrow::Cow<'_, [u8]> = percent_encoding::percent_decode(&path).into();
            match next {
                std::borrow::Cow::Borrowed(_) => return true,
                std::borrow::Cow::Owned(decoded) => path = decoded,
            }
        }
        false
    }

    pub fn headers_fit(headers: &[(String, String)]) -> bool {
        headers.len() <= Self::MAX_HEADERS
            && headers
                .iter()
                .map(|(name, value)| name.len() + value.len())
                .sum::<usize>()
                <= Self::MAX_HEADER_BYTES
    }

    pub fn fits(&self) -> bool {
        self.body.len() <= Self::MAX_BODY_BYTES
            && self.path_and_query.len() <= Self::MAX_PATH_BYTES
            && Self::headers_fit(&self.headers)
            && self.method.len() <= 16
    }
}

#[cfg(test)]
mod tests {
    use super::GuestPreviewRequest;

    #[test]
    fn admits_application_routes_and_reserves_guest_control() {
        for path in ["/", "/assets/Q1%20report", "/caf%C3%A9", "/_sandbox-ui"] {
            assert!(GuestPreviewRequest::allows_application_path(path));
        }
        for path in ["", "relative", "/_sandbox", "/_sandbox/status"] {
            assert!(!GuestPreviewRequest::allows_application_path(path));
        }
    }
}
