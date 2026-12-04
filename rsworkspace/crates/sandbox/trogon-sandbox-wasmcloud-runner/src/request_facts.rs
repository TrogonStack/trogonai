/// The parts of a request the routing decision reads.
pub struct RequestFacts<'a> {
    pub is_post: bool,
    pub path: &'a str,
    pub provided_token: Option<&'a [u8]>,
}
