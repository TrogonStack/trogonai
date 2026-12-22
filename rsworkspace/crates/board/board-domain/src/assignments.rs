use crate::tenant_definitions::{valid_definition_id, valid_option_id};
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
    pub fn valid_ids(&self) -> bool {
        self.issue_type.as_deref().is_none_or(valid_definition_id)
            && self.fields.iter().all(|(id, value)| {
                valid_definition_id(id)
                    && match value {
                        FieldValue::SingleSelect(option) => valid_option_id(option),
                        FieldValue::MultiSelect(options) => options.iter().all(|option| valid_option_id(option)),
                        _ => true,
                    }
            })
    }

    pub fn empty(&self) -> bool {
        self.issue_type.is_none() && self.fields.is_empty()
    }
}
