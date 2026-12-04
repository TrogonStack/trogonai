use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldValue {
    Text(String),
    Number(f64),
    Date(String),
    SingleSelect(String),
    MultiSelect(BTreeSet<String>),
}
impl FieldValue {
    pub fn matches_filter(&self, filter: &Self) -> bool {
        match (self, filter) {
            (Self::MultiSelect(actual), Self::MultiSelect(wanted)) => wanted.is_subset(actual),
            _ => self == filter,
        }
    }
    pub fn contains_option(&self, id: &str) -> bool {
        match self {
            Self::SingleSelect(value) => value == id,
            Self::MultiSelect(values) => values.contains(id),
            _ => false,
        }
    }
}

pub(crate) fn valid_date(text: &str) -> bool {
    text.len() == 10 && chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()
}
