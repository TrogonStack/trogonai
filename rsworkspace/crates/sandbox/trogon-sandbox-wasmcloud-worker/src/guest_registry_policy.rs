use trogon_sandbox_oci::is_loopback_registry;

use crate::SpecAdmissionError;

#[derive(Debug, Clone, Default)]
pub struct GuestRegistryPolicy {
    publish: String,
    allowed: Vec<String>,
}

impl GuestRegistryPolicy {
    pub fn new(publish: &str, allowed: &[String]) -> Self {
        Self {
            publish: publish.to_owned(),
            allowed: allowed
                .iter()
                .filter(|registry| !registry.trim().is_empty())
                .map(|registry| registry.trim().to_owned())
                .collect(),
        }
    }

    pub(crate) fn check(&self, registry: &str) -> Result<(), SpecAdmissionError> {
        let authority = origin(registry);
        let local =
            is_loopback_registry(registry) || authority.as_ref().is_some_and(|(host, _)| is_loopback_registry(host));
        let publishing = registry.eq_ignore_ascii_case(&self.publish)
            || authority.is_some_and(|actual| origin(&self.publish).as_ref() == Some(&actual));
        if (local || publishing) && !self.allowed(registry) {
            return Err(SpecAdmissionError::GuestRegistry);
        }
        Ok(())
    }

    pub(crate) fn allows_loopback_http(&self, registry: &str) -> bool {
        is_loopback_registry(registry) && self.allowed(registry)
    }

    fn allowed(&self, registry: &str) -> bool {
        self.allowed
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(registry))
    }
}

fn origin(registry: &str) -> Option<(String, Option<u16>)> {
    let url = reqwest::Url::parse(&format!("https://{registry}/")).ok()?;
    Some((url.host_str()?.trim_end_matches('.').to_owned(), url.port()))
}
