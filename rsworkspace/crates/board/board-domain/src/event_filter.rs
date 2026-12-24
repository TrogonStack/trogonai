use crate::channel_pattern::ChannelPattern;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EventFilter {
    pub channel: Option<ChannelPattern>,
    pub thread: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub mention: Option<String>,
    pub author: Option<String>,
    pub text: Option<String>,
    pub kinds: BTreeSet<String>,
    pub task_states: BTreeSet<String>,
    pub include_bookkeeping: bool,
}
