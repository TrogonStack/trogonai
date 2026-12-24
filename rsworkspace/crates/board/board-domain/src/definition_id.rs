pub fn valid_definition_id(id: &str) -> bool {
    crate::board::valid_prefixed_ulid(id, "def_")
}

pub fn valid_option_id(id: &str) -> bool {
    crate::board::valid_prefixed_ulid(id, "opt_")
}
