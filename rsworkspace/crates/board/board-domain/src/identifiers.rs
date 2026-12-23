pub fn valid_prefixed_ulid(value: &str, prefix: &str) -> bool {
    let Some(id) = value.strip_prefix(prefix) else {
        return false;
    };
    id.len() == 26
        && matches!(id.as_bytes()[0], b'0'..=b'7')
        && id.bytes().all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
}

pub fn valid_definition_id(id: &str) -> bool {
    valid_prefixed_ulid(id, "def_")
}

pub fn valid_option_id(id: &str) -> bool {
    valid_prefixed_ulid(id, "opt_")
}
