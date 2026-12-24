/// The claim naming the audiences a token was minted for.
pub(super) const AUDIENCE_CLAIM: &str = "aud";
/// The claim naming the OIDC client the token was issued to.
pub(super) const AUTHORIZED_PARTY_CLAIM: &str = "azp";
pub(super) const UNAUTHORIZED_PARTY: &str =
    "a token for an additional audience must name that audience as its authorized party";
