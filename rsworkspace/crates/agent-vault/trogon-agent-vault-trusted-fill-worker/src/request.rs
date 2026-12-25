//! Sign-in and contact-fill requests, validated.

use trogon_agent_vault_domain::domain::{
    CountryCode, PostalAddress, PostalAddressParts, SecretRef, SecretVersion, Website,
};
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;

use crate::failure::FillFailure;
use crate::origin::Origin;

/// The longest contact value the worker will type.
const CONTACT_VALUE_MAX_LEN: usize = 2048;

/// The longest username the worker will type.
const USERNAME_MAX_LEN: usize = 512;
/// The longest idempotency key the worker accepts.
const KEY_MAX_LEN: usize = 256;

/// Everything a sign-in needs, parsed from the wire. It holds no password.
#[derive(Debug, Clone)]
pub struct SignIn {
    pub secret_ref: SecretRef,
    pub secret_version: SecretVersion,
    pub username: String,
    pub allowed_origin: Origin,
    pub session_id: String,
    pub idempotency_key: String,
}

impl SignIn {
    pub fn parse(request: &proto::TrustedFillSignInRequest) -> Result<Self, FillFailure> {
        let invalid = |what: &str| FillFailure::InvalidRequest(what.to_owned());
        let secret_ref = SecretRef::parse(request.secret_ref.clone()).map_err(|_| invalid("secret_ref"))?;
        let secret_version = SecretVersion::new(request.secret_version).map_err(|_| invalid("secret_version"))?;
        if request.username.is_empty() || request.username.len() > USERNAME_MAX_LEN {
            return Err(invalid("username"));
        }
        let website = Website::parse(request.website.clone()).map_err(|_| invalid("website"))?;
        let allowed_origin = Origin::allowed(website.as_str(), request.allowed_origin.as_deref())
            .map_err(|_| invalid("allowed_origin"))?;
        if request.session_id.is_empty() {
            return Err(invalid("session_id"));
        }
        if request.idempotency_key.is_empty() || request.idempotency_key.len() > KEY_MAX_LEN {
            return Err(invalid("idempotency_key"));
        }
        Ok(Self {
            secret_ref,
            secret_version,
            username: request.username.clone(),
            allowed_origin,
            session_id: request.session_id.clone(),
            idempotency_key: request.idempotency_key.clone(),
        })
    }
}

/// A contact field the worker can fill, and the `autocomplete` tokens that
/// name it on a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactField {
    FullName,
    Email,
    Phone,
    AddressLine1,
    AddressLine2,
    AddressLine3,
    /// The city or town (`address-level2`).
    Locality,
    /// The state, province or county (`address-level1`).
    Region,
    PostalCode,
    /// The country: the ISO 3166-1 alpha-2 code for a `country` field, the
    /// English name for a `country-name` field.
    Country,
}

impl ContactField {
    /// The `(autocomplete token, value)` pairs the field may be located by, in
    /// order of preference. A page that does not mark its fields with one of
    /// these tokens is not filled. `value` is what the request carries; only
    /// the country is rendered differently per token.
    pub fn candidates(self, value: &str) -> Vec<(&'static str, String)> {
        let plain = |token: &'static str| vec![(token, value.to_owned())];
        match self {
            Self::FullName => plain("name"),
            Self::Email => plain("email"),
            Self::Phone => plain("tel"),
            Self::AddressLine1 => plain("address-line1"),
            Self::AddressLine2 => plain("address-line2"),
            Self::AddressLine3 => plain("address-line3"),
            Self::Locality => plain("address-level2"),
            Self::Region => plain("address-level1"),
            Self::PostalCode => plain("postal-code"),
            Self::Country => {
                let mut candidates = plain("country");
                if let Ok(country) = CountryCode::parse(value) {
                    candidates.push(("country-name", country.english_name().to_owned()));
                }
                candidates
            }
        }
    }

    /// The name used in failures and logs.
    pub const fn label(self) -> &'static str {
        match self {
            Self::FullName => "name",
            Self::Email => "email",
            Self::Phone => "phone",
            Self::AddressLine1 => "address_line1",
            Self::AddressLine2 => "address_line2",
            Self::AddressLine3 => "address_line3",
            Self::Locality => "locality",
            Self::Region => "region",
            Self::PostalCode => "postal_code",
            Self::Country => "country",
        }
    }
}

/// A contact fill, parsed from the wire. The values are personal data: `Debug`
/// shows which fields are present, never what they hold.
#[derive(Clone)]
pub struct ContactFill {
    /// The fields to fill, in the order they are typed.
    pub fields: Vec<(ContactField, String)>,
    pub allowed_origin: Origin,
    pub session_id: String,
    pub idempotency_key: String,
    pub submit: bool,
}

impl std::fmt::Debug for ContactFill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContactFill")
            .field(
                "fields",
                &self.fields.iter().map(|(field, _)| field.label()).collect::<Vec<_>>(),
            )
            .field("allowed_origin", &self.allowed_origin)
            .field("session_id", &self.session_id)
            .field("submit", &self.submit)
            .finish_non_exhaustive()
    }
}

impl ContactFill {
    pub fn parse(request: &proto::TrustedFillContactRequest) -> Result<Self, FillFailure> {
        let invalid = |what: &str| FillFailure::InvalidRequest(what.to_owned());
        let mut values: Vec<(ContactField, Option<String>)> = vec![
            (ContactField::FullName, request.full_name.clone()),
            (ContactField::Email, request.email.clone()),
            (ContactField::Phone, request.phone.clone()),
        ];
        if let Some(address) = request.postal_address.as_option() {
            let address = PostalAddress::parse(PostalAddressParts {
                lines: address.address_lines.clone(),
                locality: address.locality.clone(),
                region: address.region.clone(),
                postal_code: address.postal_code.clone(),
                country_code: address.country_code.clone(),
            })
            .map_err(|_| invalid("postal_address"))?;
            let line = |index: usize| address.lines().get(index).cloned();
            values.extend([
                (ContactField::AddressLine1, line(0)),
                (ContactField::AddressLine2, line(1)),
                (ContactField::AddressLine3, line(2)),
                (ContactField::Locality, address.locality().map(str::to_owned)),
                (ContactField::Region, address.region().map(str::to_owned)),
                (ContactField::PostalCode, address.postal_code().map(str::to_owned)),
                (
                    ContactField::Country,
                    address.country().map(|code| code.as_str().to_owned()),
                ),
            ]);
        }
        let mut fields = Vec::new();
        for (field, value) in values {
            let Some(value) = value.as_deref().map(str::trim).filter(|value| !value.is_empty()) else {
                continue;
            };
            if value.len() > CONTACT_VALUE_MAX_LEN {
                return Err(invalid(field.label()));
            }
            fields.push((field, value.to_owned()));
        }
        if fields.is_empty() {
            return Err(invalid("fields"));
        }
        // A contact item names no website, so the request must name the origin.
        let allowed_origin = request
            .allowed_origin
            .as_deref()
            .filter(|raw| !raw.is_empty())
            .and_then(|raw| Origin::exact(raw).ok())
            .ok_or_else(|| invalid("allowed_origin"))?;
        if request.session_id.is_empty() {
            return Err(invalid("session_id"));
        }
        if request.idempotency_key.is_empty() || request.idempotency_key.len() > KEY_MAX_LEN {
            return Err(invalid("idempotency_key"));
        }
        Ok(Self {
            fields,
            allowed_origin,
            session_id: request.session_id.clone(),
            idempotency_key: request.idempotency_key.clone(),
            submit: request.submit.unwrap_or(false),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> proto::TrustedFillSignInRequest {
        proto::TrustedFillSignInRequest {
            secret_ref: "vault-item/abc".into(),
            username: "alice@example.com".into(),
            website: "example.com".into(),
            session_id: "page-1".into(),
            idempotency_key: "agent-vault:attempt:1".into(),
            secret_version: 2,
            allowed_origin: None,
        }
    }

    #[test]
    fn a_complete_request_parses() {
        let parsed = SignIn::parse(&valid()).unwrap();
        assert_eq!(parsed.secret_version.get(), 2);
        assert!(parsed.allowed_origin.matches_page("https://example.com/login"));
    }

    #[test]
    fn each_missing_or_bad_field_is_refused() {
        type Change = fn(&mut proto::TrustedFillSignInRequest);
        let cases: [(&str, Change); 7] = [
            ("secret_ref", |r| r.secret_ref = String::new()),
            ("secret_version", |r| r.secret_version = 0),
            ("username", |r| r.username = String::new()),
            ("website", |r| r.website = "not a host".into()),
            ("allowed_origin", |r| r.allowed_origin = Some("https://evil.com".into())),
            ("session_id", |r| r.session_id = String::new()),
            ("idempotency_key", |r| r.idempotency_key = String::new()),
        ];
        for (field, change) in cases {
            let mut request = valid();
            change(&mut request);
            assert_eq!(
                SignIn::parse(&request).unwrap_err(),
                FillFailure::InvalidRequest(field.to_owned())
            );
        }
    }

    fn contact() -> proto::TrustedFillContactRequest {
        proto::TrustedFillContactRequest {
            full_name: Some("Alice Example".into()),
            email: Some("alice@example.com".into()),
            phone: None,
            postal_address: Default::default(),
            session_id: "page-1".into(),
            idempotency_key: "agent-vault:attempt:2".into(),
            allowed_origin: Some("https://shop.example.com".into()),
            submit: None,
        }
    }

    #[test]
    fn a_contact_names_its_fields_by_carrying_them() {
        let parsed = ContactFill::parse(&contact()).unwrap();
        let named: Vec<_> = parsed.fields.iter().map(|(field, _)| *field).collect();
        assert_eq!(named, [ContactField::FullName, ContactField::Email]);
        assert!(!parsed.submit, "no submit unless the request says so");
        assert!(parsed.allowed_origin.matches_page("https://shop.example.com/checkout"));
    }

    fn address() -> trogonai_proto::agent_vault::types_v1alpha1::ContactAddress {
        trogonai_proto::agent_vault::types_v1alpha1::ContactAddress {
            address_lines: vec!["1 Main St".into(), "Apt 4".into()],
            locality: Some("Springfield".into()),
            region: Some("IL".into()),
            postal_code: Some("62701".into()),
            country_code: Some("us".into()),
            ..Default::default()
        }
    }

    #[test]
    fn a_structured_address_becomes_one_field_per_part_in_typing_order() {
        let mut request = contact();
        request.postal_address = buffa::MessageField::some(address());
        let parsed = ContactFill::parse(&request).unwrap();
        let fields: Vec<_> = parsed
            .fields
            .iter()
            .map(|(field, value)| (*field, value.as_str()))
            .collect();
        assert_eq!(
            fields,
            [
                (ContactField::FullName, "Alice Example"),
                (ContactField::Email, "alice@example.com"),
                (ContactField::AddressLine1, "1 Main St"),
                (ContactField::AddressLine2, "Apt 4"),
                (ContactField::Locality, "Springfield"),
                (ContactField::Region, "IL"),
                (ContactField::PostalCode, "62701"),
                (ContactField::Country, "US"),
            ]
        );
    }

    #[test]
    fn an_address_with_an_unknown_country_or_too_many_lines_is_refused() {
        for change in [
            (|a: &mut trogonai_proto::agent_vault::types_v1alpha1::ContactAddress| a.country_code = Some("ZZ".into()))
                as fn(&mut trogonai_proto::agent_vault::types_v1alpha1::ContactAddress),
            |a| a.address_lines = vec!["a".into(), "b".into(), "c".into(), "d".into()],
            |a| a.address_lines = vec!["x".repeat(CONTACT_VALUE_MAX_LEN + 1)],
        ] {
            let mut bad = address();
            change(&mut bad);
            let mut request = contact();
            request.postal_address = buffa::MessageField::some(bad);
            assert_eq!(
                ContactFill::parse(&request).unwrap_err(),
                FillFailure::InvalidRequest("postal_address".to_owned())
            );
        }
    }

    #[test]
    fn a_country_is_located_by_code_then_by_english_name() {
        assert_eq!(
            ContactField::Country.candidates("CO"),
            [("country", "CO".to_owned()), ("country-name", "Colombia".to_owned())]
        );
        assert_eq!(
            ContactField::PostalCode.candidates("62701"),
            [("postal-code", "62701".to_owned())]
        );
    }

    #[test]
    fn the_submit_flag_is_carried_only_when_set() {
        let mut request = contact();
        request.submit = Some(true);
        assert!(ContactFill::parse(&request).unwrap().submit);
        request.submit = Some(false);
        assert!(!ContactFill::parse(&request).unwrap().submit);
    }

    #[test]
    fn a_contact_needs_a_field_an_origin_a_session_and_a_key() {
        type Change = fn(&mut proto::TrustedFillContactRequest);
        let cases: [(&str, Change); 7] = [
            ("fields", |r| {
                r.full_name = None;
                r.email = None;
            }),
            ("allowed_origin", |r| r.allowed_origin = None),
            ("allowed_origin", |r| r.allowed_origin = Some(String::new())),
            ("allowed_origin", |r| {
                r.allowed_origin = Some("https://shop.example.com/path".into())
            }),
            ("session_id", |r| r.session_id = String::new()),
            ("idempotency_key", |r| r.idempotency_key = String::new()),
            ("email", |r| r.email = Some("x".repeat(CONTACT_VALUE_MAX_LEN + 1))),
        ];
        for (field, change) in cases {
            let mut request = contact();
            change(&mut request);
            assert_eq!(
                ContactFill::parse(&request).unwrap_err(),
                FillFailure::InvalidRequest(field.to_owned())
            );
        }
    }

    #[test]
    fn a_contacts_debug_shows_no_value() {
        let text = format!("{:?}", ContactFill::parse(&contact()).unwrap());
        assert!(!text.contains("alice") && !text.contains("Alice"), "{text}");
        assert!(text.contains("email"));
    }
}
