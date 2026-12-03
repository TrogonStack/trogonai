use board_domain::board::{ChannelPath, ChannelPattern, GrantScope, Permission, Permissions};
use board_domain::thread::ThreadState;
use board_runtime::access::Caller;
use http::{HeaderMap, StatusCode};
use std::collections::{BTreeMap, BTreeSet};

use super::ReadError;

const INVALID: ReadError = ReadError(StatusCode::BAD_REQUEST, "invalid_scope", "invalid x-board-can scope");

const PERMISSIONS: [Permission; 5] = [
    Permission::Read,
    Permission::Post,
    Permission::React,
    Permission::Label,
    Permission::Manage,
];

struct Rule {
    pattern: ChannelPattern,
    can: Permissions,
}

pub(super) struct Scope(BTreeMap<String, Rule>);

impl Scope {
    pub(super) fn grant_scope(&self) -> GrantScope {
        self.0
            .values()
            .map(|rule| (rule.pattern.clone(), rule.can.clone()))
            .collect()
    }

    pub(super) fn allows_board_manage(&self) -> bool {
        winning(&self.0, &ChannelPattern::Everywhere, false).is_some_and(|cap| cap.contains(&Permission::Manage))
    }

    pub(super) fn allows_read(&self, channel: &ChannelPath) -> bool {
        winning(&self.0, &ChannelPattern::Exact(channel.clone()), false)
            .is_some_and(|cap| cap.contains(&Permission::Read))
    }

    pub(super) fn permissions_for_channel(&self, channel: &ChannelPath) -> Permissions {
        winning(&self.0, &ChannelPattern::Exact(channel.clone()), false)
            .cloned()
            .unwrap_or_default()
    }

    /// This context is usable only for the single channel checked by the caller.
    pub(super) fn for_channel(&self, caller: &Caller, channel: &ChannelPath) -> Caller {
        let mut restricted = caller.clone();
        restricted.access = caller.access.narrow(&self.permissions_for_channel(channel));
        restricted.can_create_board = false;
        restricted
    }

    pub(super) fn for_read(&self, caller: &Caller, channel: &ChannelPath) -> Result<Caller, ReadError> {
        let limited = self.for_channel(caller, channel);
        if !limited
            .access
            .delegated_cap
            .as_ref()
            .is_some_and(|cap| cap.contains(&Permission::Read))
        {
            return Err(ReadError::MISSING);
        }
        Ok(limited)
    }

    pub(super) fn summary(
        &self,
        unscoped: BTreeMap<String, Permissions>,
    ) -> Result<BTreeMap<String, Vec<Permission>>, ReadError> {
        let native: BTreeMap<_, _> = unscoped
            .into_iter()
            .map(|(key, can)| {
                let pattern = key.clone().try_into().map_err(|_| ReadError::UNAVAILABLE)?;
                Ok((key, Rule { pattern, can }))
            })
            .collect::<Result<_, ReadError>>()?;
        let keys: BTreeSet<_> = native.keys().chain(self.0.keys()).collect();
        let effective = |pattern: &ChannelPattern, fallback| {
            let base = winning(&native, pattern, fallback);
            let cap = winning(&self.0, pattern, fallback);
            PERMISSIONS
                .into_iter()
                .filter(|permission| {
                    base.is_some_and(|base| base.contains(permission))
                        && cap.is_some_and(|cap| cap.contains(permission))
                })
                .collect::<Vec<_>>()
        };
        Ok(keys
            .into_iter()
            .filter_map(|key| {
                let rule = native.get(key).or_else(|| self.0.get(key))?;
                let at = effective(&rule.pattern, false);
                (at != effective(&rule.pattern, true)).then(|| (key.clone(), at))
            })
            .collect())
    }
}

fn winning<'a>(rules: &'a BTreeMap<String, Rule>, target: &ChannelPattern, fallback: bool) -> Option<&'a Permissions> {
    rules
        .values()
        .filter_map(|rule| {
            if fallback && target == &rule.pattern {
                return None;
            }
            rule.pattern.rank_at(target).map(|rank| (rank, &rule.can))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, can)| can)
}

pub(super) fn parse(headers: &HeaderMap) -> Result<Option<Scope>, ReadError> {
    if headers.contains_key("x-board-scope") {
        return Err(INVALID);
    }
    let all = headers.get_all("x-board-can");
    let mut values = all.iter();
    let Some(scope) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() || scope.len() > 4000 {
        return Err(INVALID);
    }
    let text = scope.to_str().map_err(|_| INVALID)?;
    let mut rules = BTreeMap::new();
    for entry in text.split(';').map(str::trim).filter(|entry| !entry.is_empty()) {
        let (pattern, permissions) = entry.split_once('=').ok_or(INVALID)?;
        let pattern = pattern.trim();
        if pattern != "*" && !super::writes::validates_channel(pattern.strip_suffix('/').unwrap_or(pattern)) {
            return Err(INVALID);
        }
        let rule = Rule {
            pattern: pattern.to_owned().try_into().map_err(|_| INVALID)?,
            can: parse_permissions(permissions.trim())?,
        };
        if rules.insert(pattern.to_owned(), rule).is_some() {
            return Err(INVALID);
        }
    }
    if rules.is_empty() {
        return Err(INVALID);
    }
    Ok(Some(Scope(rules)))
}

fn parse_permissions(text: &str) -> Result<Permissions, ReadError> {
    use Permission::{Label, Manage, Post, React, Read};
    if text == "all" {
        return Ok(PERMISSIONS.into_iter().collect());
    }
    let mut allowed = Permissions::new();
    if !text.is_empty() {
        for item in text.split(',').map(str::trim) {
            let implied: &[Permission] = match item {
                "read" | "sync" => &[Read],
                "post" => &[Post],
                "react" => &[Read, React],
                "label" => &[Read, Label],
                "manage" => &[Read, Post, React, Label, Manage],
                _ => return Err(INVALID),
            };
            allowed.extend(implied);
        }
    }
    Ok(allowed)
}

pub(super) fn channel_of(state: &ThreadState) -> Result<ChannelPath, ReadError> {
    state
        .channel
        .as_deref()
        .ok_or(ReadError::MISSING)?
        .parse()
        .map_err(|_| ReadError::UNAVAILABLE)
}
