/// What the scan gate does with a vulnerability that carries no CVSS score.
///
/// An unscored finding cannot be compared with the threshold, so the gate refuses it unless the operator
/// explicitly passes unscored findings.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum UnscoredFindings {
    /// The scan fails when any vulnerability has no CVSS score.
    Refuse,
    /// Vulnerabilities without a CVSS score do not count against the threshold.
    Allow,
}

impl UnscoredFindings {
    /// Reads the operator's explicit `allow` choice, where the unset choice is [`UnscoredFindings::Refuse`].
    pub fn from_allow(allow: bool) -> Self {
        if allow { Self::Allow } else { Self::Refuse }
    }
}
