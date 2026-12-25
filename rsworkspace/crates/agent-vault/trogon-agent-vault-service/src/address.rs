//! Conversions between the domain postal address and its wire form.

use trogon_agent_vault_domain::domain::{AddressError, PostalAddress, PostalAddressParts};
use trogonai_proto::agent_vault::types_v1alpha1::ContactAddress;

/// Parses a wire address. A missing or all-blank address is no address.
pub fn from_wire(address: Option<&ContactAddress>) -> Result<Option<PostalAddress>, AddressError> {
    let Some(address) = address else { return Ok(None) };
    let parts = PostalAddressParts {
        lines: address.address_lines.clone(),
        locality: non_blank(address.locality.as_deref()),
        region: non_blank(address.region.as_deref()),
        postal_code: non_blank(address.postal_code.as_deref()),
        country_code: non_blank(address.country_code.as_deref()),
    };
    match PostalAddress::parse(parts) {
        Ok(parsed) => Ok(Some(parsed)),
        Err(AddressError::Empty) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The wire form of a parsed address.
pub fn to_wire(address: &PostalAddress) -> ContactAddress {
    ContactAddress {
        address_lines: address.lines().to_vec(),
        locality: address.locality().map(str::to_owned),
        region: address.region().map(str::to_owned),
        postal_code: address.postal_code().map(str::to_owned),
        country_code: address.country().map(|country| country.as_str().to_owned()),
    }
}

fn non_blank(text: Option<&str>) -> Option<String> {
    text.filter(|text| !text.trim().is_empty()).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire() -> ContactAddress {
        ContactAddress {
            address_lines: vec!["1 Main St".into(), " ".into()],
            locality: Some("Springfield".into()),
            region: Some("IL".into()),
            postal_code: Some("62701".into()),
            country_code: Some("us".into()),
            ..Default::default()
        }
    }

    #[test]
    fn a_wire_address_round_trips_normalized() {
        let parsed = from_wire(Some(&wire())).unwrap().unwrap();
        let back = to_wire(&parsed);
        assert_eq!(back.address_lines, vec!["1 Main St".to_owned()]);
        assert_eq!(back.country_code.as_deref(), Some("US"));
        assert_eq!(from_wire(Some(&back)).unwrap().unwrap(), parsed);
    }

    #[test]
    fn a_missing_or_blank_address_is_none() {
        assert!(from_wire(None).unwrap().is_none());
        assert!(from_wire(Some(&ContactAddress::default())).unwrap().is_none());
    }

    #[test]
    fn an_unknown_country_is_refused() {
        let mut bad = wire();
        bad.country_code = Some("ZZ".into());
        assert_eq!(from_wire(Some(&bad)), Err(AddressError::UnknownCountry));
    }
}
