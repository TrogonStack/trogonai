use trogon_sandbox_wasmkernel_protocol::Who;

/// The guest account called `name`.
pub(crate) fn who_named(name: &str) -> Option<Who> {
    match name {
        "user" => Some(Who::User),
        "root" => Some(Who::Root),
        _ => None,
    }
}

pub(crate) fn name_of(who: Who) -> &'static str {
    match who {
        Who::User => "user",
        Who::Root => "root",
    }
}

pub(crate) fn home_of(who: Who) -> &'static str {
    match who {
        Who::User => "/home/user",
        Who::Root => "/root",
    }
}
