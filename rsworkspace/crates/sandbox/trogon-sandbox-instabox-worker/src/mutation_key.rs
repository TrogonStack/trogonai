pub(crate) fn mutation_key(action: &str) -> String {
    format!("instabox-{action}-{}", uuid::Uuid::new_v4().simple())
}
