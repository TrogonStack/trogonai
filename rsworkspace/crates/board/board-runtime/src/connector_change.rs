use std::collections::BTreeMap;

use anyhow::Result;
use board_domain::{
    emoji::Emoji,
    thread::{ConnectorActor, ConnectorLink, Content},
};

use crate::{Store, access::Caller};

pub enum ConnectorTargetInput<'a> {
    Message(&'a str),
    Origin { thread: &'a str, message: &'a str },
}

pub enum ConnectorReaction {
    Add,
    Remove,
}

pub enum ConnectorMutationInput {
    Edit {
        content: Content,
        revision: Option<u64>,
        mentioned: BTreeMap<String, ConnectorActor>,
    },
    Delete {
        revision: Option<u64>,
    },
    React {
        emoji: Emoji,
        change: ConnectorReaction,
    },
    Labels {
        changes: BTreeMap<String, Option<String>>,
        expected: BTreeMap<String, Option<String>>,
    },
    Links {
        links: Vec<ConnectorLink>,
    },
}

pub struct ConnectorChangeInput<'a> {
    pub key: &'a str,
    pub from: Option<&'a str>,
    pub author: &'a str,
    pub display: ConnectorActor,
    pub target: ConnectorTargetInput<'a>,
    pub change: ConnectorMutationInput,
}

impl Store {
    pub async fn change_connector_message(
        &self,
        _board: &str,
        _caller: &Caller,
        _input: ConnectorChangeInput<'_>,
    ) -> Result<Option<String>> {
        Err(crate::InvalidRequest("generic connector changes are unavailable").into())
    }
}
