//! A postal address as a person gives it to a web form: address lines, city,
//! region, postal code and country. Every part is parsed here, once, so a
//! stored or filled address already holds its rules.

use std::fmt;

use super::text::TextFieldError;

/// Most address lines one address may carry (`address-line1` to `address-line3`).
pub const MAX_ADDRESS_LINES: usize = 3;
const LINE_MAX_LEN: usize = 256;
const PART_MAX_LEN: usize = 128;
const POSTAL_CODE_MAX_LEN: usize = 32;

/// Why an address or one of its parts was refused. The refusal never echoes the
/// value: an address is personal data.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    #[error(transparent)]
    Text(#[from] TextFieldError),
    #[error("country code is not an assigned ISO 3166-1 alpha-2 code")]
    UnknownCountry,
    #[error("an address carries at most {MAX_ADDRESS_LINES} lines")]
    TooManyLines,
    #[error("an address needs at least one part")]
    Empty,
}

/// The ISO 3166-1 alpha-2 code of an assigned country or territory, in upper
/// case, such as `US` or `CO`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CountryCode(&'static str);

impl CountryCode {
    /// Accepts an assigned code in either case, ignoring surrounding space.
    pub fn parse(raw: &str) -> Result<Self, AddressError> {
        let wanted = raw.trim().to_ascii_uppercase();
        COUNTRIES
            .iter()
            .find(|(code, _)| *code == wanted)
            .map(|(code, _)| Self(code))
            .ok_or(AddressError::UnknownCountry)
    }

    pub const fn as_str(self) -> &'static str {
        self.0
    }

    /// The English short name a `country-name` form field expects.
    pub fn english_name(self) -> &'static str {
        COUNTRIES
            .iter()
            .find(|(code, _)| *code == self.0)
            .map_or(self.0, |(_, name)| name)
    }

    /// Every assigned code, for a country picker.
    pub fn all() -> impl Iterator<Item = Self> {
        COUNTRIES.iter().map(|(code, _)| Self(code))
    }
}

impl fmt::Display for CountryCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// The raw parts of an address, before they are parsed.
#[derive(Debug, Clone, Default)]
pub struct PostalAddressParts {
    pub lines: Vec<String>,
    pub locality: Option<String>,
    pub region: Option<String>,
    pub postal_code: Option<String>,
    pub country_code: Option<String>,
}

/// A structured postal address with at least one part present. Blank parts are
/// dropped and the rest trimmed, so the same address has one spelling.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PostalAddress {
    lines: Vec<String>,
    locality: Option<String>,
    region: Option<String>,
    postal_code: Option<String>,
    country: Option<CountryCode>,
}

fn optional_part(field: &'static str, raw: Option<String>, max: usize) -> Result<Option<String>, AddressError> {
    let Some(raw) = raw else { return Ok(None) };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max {
        return Err(TextFieldError::TooLong { field, max }.into());
    }
    if trimmed.chars().any(char::is_control) {
        return Err(TextFieldError::ContainsControlCharacter { field }.into());
    }
    Ok(Some(trimmed.to_owned()))
}

impl PostalAddress {
    pub fn parse(parts: PostalAddressParts) -> Result<Self, AddressError> {
        let mut lines = Vec::new();
        for raw in parts.lines {
            if let Some(line) = optional_part("address_line", Some(raw), LINE_MAX_LEN)? {
                lines.push(line);
            }
        }
        if lines.len() > MAX_ADDRESS_LINES {
            return Err(AddressError::TooManyLines);
        }
        let country = match parts.country_code.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(raw) => Some(CountryCode::parse(raw)?),
        };
        let address = Self {
            lines,
            locality: optional_part("locality", parts.locality, PART_MAX_LEN)?,
            region: optional_part("region", parts.region, PART_MAX_LEN)?,
            postal_code: optional_part("postal_code", parts.postal_code, POSTAL_CODE_MAX_LEN)?,
            country,
        };
        if address.is_empty() {
            return Err(AddressError::Empty);
        }
        Ok(address)
    }

    fn is_empty(&self) -> bool {
        self.lines.is_empty()
            && self.locality.is_none()
            && self.region.is_none()
            && self.postal_code.is_none()
            && self.country.is_none()
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn locality(&self) -> Option<&str> {
        self.locality.as_deref()
    }

    pub fn region(&self) -> Option<&str> {
        self.region.as_deref()
    }

    pub fn postal_code(&self) -> Option<&str> {
        self.postal_code.as_deref()
    }

    pub fn country(&self) -> Option<CountryCode> {
        self.country
    }
}

/// An address is personal data, so debug output names no part of it.
impl fmt::Debug for PostalAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostalAddress")
            .field("lines", &self.lines.len())
            .field("country", &self.country)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts() -> PostalAddressParts {
        PostalAddressParts {
            lines: vec!["  1 Main St ".into(), "Apt 4".into(), "  ".into()],
            locality: Some("Springfield".into()),
            region: Some("IL".into()),
            postal_code: Some("62701".into()),
            country_code: Some("us".into()),
        }
    }

    #[test]
    fn a_full_address_is_trimmed_and_the_country_normalized() {
        let address = PostalAddress::parse(parts()).unwrap();
        assert_eq!(address.lines(), ["1 Main St", "Apt 4"]);
        assert_eq!(address.locality(), Some("Springfield"));
        assert_eq!(address.country().unwrap().as_str(), "US");
        assert_eq!(address.country().unwrap().english_name(), "United States");
    }

    #[test]
    fn blank_parts_are_dropped_and_an_all_blank_address_is_refused() {
        let blank = PostalAddressParts {
            lines: vec![" ".into()],
            locality: Some(String::new()),
            ..PostalAddressParts::default()
        };
        assert_eq!(PostalAddress::parse(blank), Err(AddressError::Empty));
    }

    #[test]
    fn an_unassigned_or_malformed_country_is_refused() {
        for raw in ["ZZ", "USA", "U", "1A", "XK"] {
            let mut bad = parts();
            bad.country_code = Some(raw.into());
            assert_eq!(PostalAddress::parse(bad), Err(AddressError::UnknownCountry), "{raw}");
        }
    }

    #[test]
    fn more_than_three_lines_or_an_oversized_part_is_refused() {
        let mut many = parts();
        many.lines = vec!["a".into(), "b".into(), "c".into(), "d".into()];
        assert_eq!(PostalAddress::parse(many), Err(AddressError::TooManyLines));
        let mut long = parts();
        long.postal_code = Some("9".repeat(33));
        assert!(matches!(
            PostalAddress::parse(long),
            Err(AddressError::Text(TextFieldError::TooLong {
                field: "postal_code",
                ..
            }))
        ));
    }

    #[test]
    fn a_control_character_is_refused_without_echoing_it() {
        let mut bad = parts();
        bad.locality = Some("Spring\nfield".into());
        let error = PostalAddress::parse(bad).unwrap_err();
        assert!(!error.to_string().contains("Spring"));
    }

    #[test]
    fn debug_output_names_no_part_of_the_address() {
        let rendered = format!("{:?}", PostalAddress::parse(parts()).unwrap());
        assert!(!rendered.contains("Main"));
        assert!(!rendered.contains("62701"));
    }

    #[test]
    fn every_listed_code_is_two_upper_case_letters_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for country in CountryCode::all() {
            assert_eq!(country.as_str().len(), 2);
            assert!(country.as_str().bytes().all(|b| b.is_ascii_uppercase()));
            assert!(seen.insert(country), "duplicate {country}");
            assert_eq!(CountryCode::parse(country.as_str()), Ok(country));
        }
    }
}

/// ISO 3166-1 alpha-2 codes with their English short names.
const COUNTRIES: &[(&str, &str)] = &[
    ("AD", "Andorra"),
    ("AE", "United Arab Emirates"),
    ("AF", "Afghanistan"),
    ("AG", "Antigua and Barbuda"),
    ("AI", "Anguilla"),
    ("AL", "Albania"),
    ("AM", "Armenia"),
    ("AO", "Angola"),
    ("AQ", "Antarctica"),
    ("AR", "Argentina"),
    ("AS", "American Samoa"),
    ("AT", "Austria"),
    ("AU", "Australia"),
    ("AW", "Aruba"),
    ("AX", "Aland Islands"),
    ("AZ", "Azerbaijan"),
    ("BA", "Bosnia and Herzegovina"),
    ("BB", "Barbados"),
    ("BD", "Bangladesh"),
    ("BE", "Belgium"),
    ("BF", "Burkina Faso"),
    ("BG", "Bulgaria"),
    ("BH", "Bahrain"),
    ("BI", "Burundi"),
    ("BJ", "Benin"),
    ("BL", "Saint Barthelemy"),
    ("BM", "Bermuda"),
    ("BN", "Brunei Darussalam"),
    ("BO", "Bolivia"),
    ("BQ", "Bonaire, Sint Eustatius and Saba"),
    ("BR", "Brazil"),
    ("BS", "Bahamas"),
    ("BT", "Bhutan"),
    ("BV", "Bouvet Island"),
    ("BW", "Botswana"),
    ("BY", "Belarus"),
    ("BZ", "Belize"),
    ("CA", "Canada"),
    ("CC", "Cocos (Keeling) Islands"),
    ("CD", "Congo, The Democratic Republic of the"),
    ("CF", "Central African Republic"),
    ("CG", "Congo"),
    ("CH", "Switzerland"),
    ("CI", "Cote d'Ivoire"),
    ("CK", "Cook Islands"),
    ("CL", "Chile"),
    ("CM", "Cameroon"),
    ("CN", "China"),
    ("CO", "Colombia"),
    ("CR", "Costa Rica"),
    ("CU", "Cuba"),
    ("CV", "Cabo Verde"),
    ("CW", "Curacao"),
    ("CX", "Christmas Island"),
    ("CY", "Cyprus"),
    ("CZ", "Czechia"),
    ("DE", "Germany"),
    ("DJ", "Djibouti"),
    ("DK", "Denmark"),
    ("DM", "Dominica"),
    ("DO", "Dominican Republic"),
    ("DZ", "Algeria"),
    ("EC", "Ecuador"),
    ("EE", "Estonia"),
    ("EG", "Egypt"),
    ("EH", "Western Sahara"),
    ("ER", "Eritrea"),
    ("ES", "Spain"),
    ("ET", "Ethiopia"),
    ("FI", "Finland"),
    ("FJ", "Fiji"),
    ("FK", "Falkland Islands (Malvinas)"),
    ("FM", "Micronesia, Federated States of"),
    ("FO", "Faroe Islands"),
    ("FR", "France"),
    ("GA", "Gabon"),
    ("GB", "United Kingdom"),
    ("GD", "Grenada"),
    ("GE", "Georgia"),
    ("GF", "French Guiana"),
    ("GG", "Guernsey"),
    ("GH", "Ghana"),
    ("GI", "Gibraltar"),
    ("GL", "Greenland"),
    ("GM", "Gambia"),
    ("GN", "Guinea"),
    ("GP", "Guadeloupe"),
    ("GQ", "Equatorial Guinea"),
    ("GR", "Greece"),
    ("GS", "South Georgia and the South Sandwich Islands"),
    ("GT", "Guatemala"),
    ("GU", "Guam"),
    ("GW", "Guinea-Bissau"),
    ("GY", "Guyana"),
    ("HK", "Hong Kong"),
    ("HM", "Heard Island and McDonald Islands"),
    ("HN", "Honduras"),
    ("HR", "Croatia"),
    ("HT", "Haiti"),
    ("HU", "Hungary"),
    ("ID", "Indonesia"),
    ("IE", "Ireland"),
    ("IL", "Israel"),
    ("IM", "Isle of Man"),
    ("IN", "India"),
    ("IO", "British Indian Ocean Territory"),
    ("IQ", "Iraq"),
    ("IR", "Iran"),
    ("IS", "Iceland"),
    ("IT", "Italy"),
    ("JE", "Jersey"),
    ("JM", "Jamaica"),
    ("JO", "Jordan"),
    ("JP", "Japan"),
    ("KE", "Kenya"),
    ("KG", "Kyrgyzstan"),
    ("KH", "Cambodia"),
    ("KI", "Kiribati"),
    ("KM", "Comoros"),
    ("KN", "Saint Kitts and Nevis"),
    ("KP", "Korea, Democratic People's Republic of"),
    ("KR", "Korea, Republic of"),
    ("KW", "Kuwait"),
    ("KY", "Cayman Islands"),
    ("KZ", "Kazakhstan"),
    ("LA", "Lao People's Democratic Republic"),
    ("LB", "Lebanon"),
    ("LC", "Saint Lucia"),
    ("LI", "Liechtenstein"),
    ("LK", "Sri Lanka"),
    ("LR", "Liberia"),
    ("LS", "Lesotho"),
    ("LT", "Lithuania"),
    ("LU", "Luxembourg"),
    ("LV", "Latvia"),
    ("LY", "Libya"),
    ("MA", "Morocco"),
    ("MC", "Monaco"),
    ("MD", "Moldova"),
    ("ME", "Montenegro"),
    ("MF", "Saint Martin (French part)"),
    ("MG", "Madagascar"),
    ("MH", "Marshall Islands"),
    ("MK", "North Macedonia"),
    ("ML", "Mali"),
    ("MM", "Myanmar"),
    ("MN", "Mongolia"),
    ("MO", "Macao"),
    ("MP", "Northern Mariana Islands"),
    ("MQ", "Martinique"),
    ("MR", "Mauritania"),
    ("MS", "Montserrat"),
    ("MT", "Malta"),
    ("MU", "Mauritius"),
    ("MV", "Maldives"),
    ("MW", "Malawi"),
    ("MX", "Mexico"),
    ("MY", "Malaysia"),
    ("MZ", "Mozambique"),
    ("NA", "Namibia"),
    ("NC", "New Caledonia"),
    ("NE", "Niger"),
    ("NF", "Norfolk Island"),
    ("NG", "Nigeria"),
    ("NI", "Nicaragua"),
    ("NL", "Netherlands"),
    ("NO", "Norway"),
    ("NP", "Nepal"),
    ("NR", "Nauru"),
    ("NU", "Niue"),
    ("NZ", "New Zealand"),
    ("OM", "Oman"),
    ("PA", "Panama"),
    ("PE", "Peru"),
    ("PF", "French Polynesia"),
    ("PG", "Papua New Guinea"),
    ("PH", "Philippines"),
    ("PK", "Pakistan"),
    ("PL", "Poland"),
    ("PM", "Saint Pierre and Miquelon"),
    ("PN", "Pitcairn"),
    ("PR", "Puerto Rico"),
    ("PS", "Palestine, State of"),
    ("PT", "Portugal"),
    ("PW", "Palau"),
    ("PY", "Paraguay"),
    ("QA", "Qatar"),
    ("RE", "Reunion"),
    ("RO", "Romania"),
    ("RS", "Serbia"),
    ("RU", "Russian Federation"),
    ("RW", "Rwanda"),
    ("SA", "Saudi Arabia"),
    ("SB", "Solomon Islands"),
    ("SC", "Seychelles"),
    ("SD", "Sudan"),
    ("SE", "Sweden"),
    ("SG", "Singapore"),
    ("SH", "Saint Helena, Ascension and Tristan da Cunha"),
    ("SI", "Slovenia"),
    ("SJ", "Svalbard and Jan Mayen"),
    ("SK", "Slovakia"),
    ("SL", "Sierra Leone"),
    ("SM", "San Marino"),
    ("SN", "Senegal"),
    ("SO", "Somalia"),
    ("SR", "Suriname"),
    ("SS", "South Sudan"),
    ("ST", "Sao Tome and Principe"),
    ("SV", "El Salvador"),
    ("SX", "Sint Maarten (Dutch part)"),
    ("SY", "Syrian Arab Republic"),
    ("SZ", "Eswatini"),
    ("TC", "Turks and Caicos Islands"),
    ("TD", "Chad"),
    ("TF", "French Southern Territories"),
    ("TG", "Togo"),
    ("TH", "Thailand"),
    ("TJ", "Tajikistan"),
    ("TK", "Tokelau"),
    ("TL", "Timor-Leste"),
    ("TM", "Turkmenistan"),
    ("TN", "Tunisia"),
    ("TO", "Tonga"),
    ("TR", "Turkey"),
    ("TT", "Trinidad and Tobago"),
    ("TV", "Tuvalu"),
    ("TW", "Taiwan"),
    ("TZ", "Tanzania"),
    ("UA", "Ukraine"),
    ("UG", "Uganda"),
    ("UM", "United States Minor Outlying Islands"),
    ("US", "United States"),
    ("UY", "Uruguay"),
    ("UZ", "Uzbekistan"),
    ("VA", "Holy See (Vatican City State)"),
    ("VC", "Saint Vincent and the Grenadines"),
    ("VE", "Venezuela"),
    ("VG", "Virgin Islands, British"),
    ("VI", "Virgin Islands, U.S."),
    ("VN", "Viet Nam"),
    ("VU", "Vanuatu"),
    ("WF", "Wallis and Futuna"),
    ("WS", "Samoa"),
    ("YE", "Yemen"),
    ("YT", "Mayotte"),
    ("ZA", "South Africa"),
    ("ZM", "Zambia"),
    ("ZW", "Zimbabwe"),
];
