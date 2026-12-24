use board_domain::thread::ActorProfile;

pub(super) struct ReactionActor {
    pub(super) is_workload: Option<bool>,
    pub(super) profile: Option<ActorProfile>,
}
