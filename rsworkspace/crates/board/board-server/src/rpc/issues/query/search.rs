use super::*;
#[derive(Debug)]
pub(super) struct Term {
    key: String,
    value: String,
}

fn status_label(status: &IssueStatus) -> &'static str {
    match status {
        IssueStatus::Backlog => "backlog",
        IssueStatus::Todo => "todo",
        IssueStatus::InProgress => "in_progress",
        IssueStatus::InReview => "in_review",
        IssueStatus::Done => "done",
        IssueStatus::NotPlanned => "not_planned",
        IssueStatus::Duplicate { .. } => "duplicate",
    }
}
impl Term {
    fn matches(&self, issue: &Issue) -> bool {
        let data = &issue.data;
        let v = self.value.as_str();
        let same = |s: &str| s.to_lowercase() == v;
        match self.key.as_str() {
            "is" if v == "pinned" => issue.pinned,
            "is" | "state" => v == "issue" || issue.is_open() == (v == "open"),
            "status" => status_label(&data.status) == v.replace([' ', '-'], "_"),
            "category" => data.status.category() == v,
            "author" => same(&issue.author),
            "assignee" => data.assignees.iter().any(|s| same(s)),
            "label" => data.labels.iter().any(|s| same(s)),
            "type" => {
                data.issue_type.as_deref().is_some_and(same)
                    || data.tenant.type_name.as_deref().is_some_and(same)
                    || data.tenant.issue_type.as_deref().is_some_and(same)
            }
            "milestone" => data.milestone.as_deref().is_some_and(same),
            "channel" => same(data.channel.as_str()),
            "no" => match v {
                "label" => data.labels.is_empty(),
                "assignee" => data.assignees.is_empty(),
                "type" => data.issue_type.is_none() && data.tenant.issue_type.is_none(),
                _ => data.milestone.is_none(),
            },
            _ => {
                if let Some(number) = v.strip_prefix('#').and_then(|s| s.parse::<u64>().ok()) {
                    issue.number == number
                } else {
                    data.title.to_lowercase().contains(v) || data.body.to_lowercase().contains(v)
                }
            }
        }
    }
}

#[derive(Debug)]
pub(super) enum Query {
    All(Vec<Query>),
    Any(Vec<Query>),
    Not(Box<Query>),
    Atom(Term),
}

#[derive(Clone, Copy, Default)]
pub(super) enum Sort {
    CreatedAsc,
    #[default]
    CreatedDesc,
    UpdatedAsc,
    UpdatedDesc,
}
impl Sort {
    pub(super) fn key(self, issue: &Issue) -> (u64, u64) {
        let time = match self {
            Self::CreatedAsc | Self::CreatedDesc => issue.created_at_ms,
            Self::UpdatedAsc | Self::UpdatedDesc => issue.updated_at_ms,
        };
        match self {
            Self::CreatedAsc | Self::UpdatedAsc => (time, issue.number),
            Self::CreatedDesc | Self::UpdatedDesc => (!time, !issue.number),
        }
    }
}

impl Query {
    pub(super) fn matches(&self, issue: &Issue) -> bool {
        match self {
            Self::All(xs) => xs.iter().all(|x| x.matches(issue)),
            Self::Any(xs) => xs.iter().any(|x| x.matches(issue)),
            Self::Not(x) => !x.matches(issue),
            Self::Atom(term) => term.matches(issue),
        }
    }
    pub(super) fn parse(input: &str) -> RpcResult<(Self, Sort)> {
        if input.len() > 4096 {
            return Err(invalid("issue query exceeds 4096 bytes"));
        }
        let mut tokens = Vec::new();
        let mut quote = false;
        let mut word = String::new();
        for c in input.chars() {
            if c == '"' {
                quote = !quote;
                word.push(c);
            } else if !quote && (c.is_whitespace() || matches!(c, '(' | ')')) {
                if !word.is_empty() {
                    tokens.push(std::mem::take(&mut word));
                }
                if !c.is_whitespace() {
                    tokens.push(c.to_string());
                }
            } else {
                word.push(c);
            }
        }
        if quote {
            return Err(invalid("unterminated quote in issue query"));
        }
        if !word.is_empty() {
            tokens.push(word);
        }
        let mut sort = None;
        let mut operands = Vec::new();
        for token in tokens {
            if let Some(value) = token.strip_prefix("sort:") {
                if sort.is_some() {
                    return Err(invalid("issue search accepts one sort qualifier"));
                }
                sort = Some(match value {
                    "created-asc" => Sort::CreatedAsc,
                    "created-desc" => Sort::CreatedDesc,
                    "updated-asc" => Sort::UpdatedAsc,
                    "updated-desc" => Sort::UpdatedDesc,
                    _ => return Err(invalid("unknown issue sort order")),
                });
            } else {
                operands.push(token);
            }
        }
        let sort = sort.unwrap_or_default();
        if operands.is_empty() {
            return Ok((Self::All(Vec::new()), sort));
        }
        let mut cursor = operands.as_slice();
        let query = Self::or(&mut cursor, 0)?;
        if !cursor.is_empty() {
            return Err(invalid("unexpected token in issue search"));
        }
        Ok((query, sort))
    }
    fn or(input: &mut &[String], depth: u8) -> RpcResult<Self> {
        let mut options = vec![Self::and(input, depth)?];
        while input.first().is_some_and(|s| s == "OR") {
            *input = &input[1..];
            options.push(Self::and(input, depth)?);
        }
        Ok(Self::Any(options))
    }
    fn and(input: &mut &[String], depth: u8) -> RpcResult<Self> {
        let mut required = vec![Self::atom(input, depth)?];
        while let Some(token) = input.first() {
            match token.as_str() {
                "OR" | ")" => break,
                "AND" => *input = &input[1..],
                _ => {}
            }
            required.push(Self::atom(input, depth)?);
        }
        Ok(Self::All(required))
    }
    fn atom(input: &mut &[String], depth: u8) -> RpcResult<Self> {
        let (token, rest) = input.split_first().ok_or_else(|| invalid("missing search operand"))?;
        *input = rest;
        match token.as_str() {
            "(" => {
                if depth >= 5 {
                    return Err(invalid("issue search supports five nested groups"));
                }
                let group = Self::or(input, depth + 1)?;
                if !input.first().is_some_and(|s| s == ")") {
                    return Err(invalid("unclosed search group"));
                }
                *input = &input[1..];
                Ok(group)
            }
            "AND" | "OR" | ")" => Err(invalid("expected a search operand")),
            _ => Self::term(token),
        }
    }
    fn term(token: &str) -> RpcResult<Self> {
        let (raw, negative) = token.strip_prefix('-').map_or((token, false), |word| (word, true));
        let (key, value) = if raw.starts_with('"') {
            ("", raw)
        } else {
            raw.split_once(':').unwrap_or(("", raw))
        };
        let key = key.to_ascii_lowercase();
        if !matches!(
            key.as_str(),
            "" | "is"
                | "state"
                | "status"
                | "category"
                | "label"
                | "assignee"
                | "author"
                | "type"
                | "milestone"
                | "channel"
                | "no"
        ) {
            return Err(invalid("unknown issue search qualifier"));
        }
        let mut values = Vec::new();
        let mut entry = String::new();
        let mut quote = false;
        for ch in value.chars() {
            if ch == '"' {
                quote = !quote;
            } else if ch == ',' && !quote && key == "label" {
                values.push(std::mem::take(&mut entry));
            } else {
                entry.push(ch);
            }
        }
        values.push(entry);
        let options = values
            .into_iter()
            .map(|v| {
                let value = v.to_lowercase();
                if value.is_empty() {
                    return Err(invalid("empty search operand"));
                }
                if matches!(key.as_str(), "is" | "state")
                    && !matches!(value.as_str(), "open" | "closed")
                    && !(key == "is" && matches!(value.as_str(), "issue" | "pinned"))
                {
                    return Err(invalid("invalid issue state"));
                }
                if key == "no" && !matches!(value.as_str(), "label" | "assignee" | "type" | "milestone") {
                    return Err(invalid("unknown no: qualifier"));
                }
                Ok(Self::Atom(Term {
                    key: key.clone(),
                    value,
                }))
            })
            .collect::<RpcResult<Vec<_>>>()?;
        let any = Self::Any(options);
        Ok(if negative { Self::Not(Box::new(any)) } else { any })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn groups_and_literal_labels_follow_boolean_precedence() {
        let issue = Issue {
            silent_mentions: Default::default(),
            attachments: Vec::new(),
            attachment_origin: None,
            pinned: false,
            reopened_at_ms: None,
            id: "issue".into(),
            number: 1,
            revision: 1,
            author: "ada".into(),
            created_at_ms: 1,
            updated_at_ms: 1,
            data: NewIssue {
                tenant: Default::default(),
                channel: "dev".parse().unwrap(),
                title: "slow build".into(),
                body: String::new(),
                status: IssueStatus::Todo,
                labels: ["bug".into(), "has,comma".into()].into(),
                assignees: Default::default(),
                milestone: None,
                issue_type: None,
                fields: Default::default(),
            },
        };
        for q in [
            "(label:bug AND \"slow build\") OR is:closed",
            "is:issue label:other,bug -label:wip",
            "label:\"has,comma\"",
        ] {
            assert!(Query::parse(q).unwrap().0.matches(&issue), "{q}");
        }
        for q in ["label:other OR label:bug is:closed", "-label:other,bug"] {
            assert!(!Query::parse(q).unwrap().0.matches(&issue), "{q}");
        }
        for q in [
            "AND label:a",
            "is:open OR",
            "(label:a",
            "a )",
            "((((((a))))))",
            "a AND OR b",
        ] {
            assert!(Query::parse(q).is_err(), "{q}");
        }
    }
}
