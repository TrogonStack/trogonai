use crate::{field_value::FieldValue, option_definition::OptionDefinition};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Assignments {
    pub issue_type: Option<String>,
    pub fields: BTreeMap<String, FieldValue>,
    #[serde(skip)]
    pub type_name: Option<String>,
    #[serde(skip)]
    pub field_names: BTreeMap<String, String>,
    #[serde(skip)]
    pub option_names: BTreeMap<String, String>,
    #[serde(skip)]
    pub selected_options: BTreeMap<String, Vec<OptionDefinition>>,
    #[serde(skip)]
    pub pinned_fields: BTreeSet<String>,
}
impl Assignments {
    pub fn empty(&self) -> bool {
        self.issue_type.is_none() && self.fields.is_empty()
    }
}
