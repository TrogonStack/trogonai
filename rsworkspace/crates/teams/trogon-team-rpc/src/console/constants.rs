pub(super) const GET_TEAM: &str = "/trogonai.teams.v1alpha1.TeamService/GetTeam";
pub(super) const ACTIVITY: &str = "/trogonai.teams.v1alpha1.TeamCollaborationService/GetActivity";
pub(super) const HISTORY: &str = "/trogonai.teams.v1alpha1.TeamCollaborationService/GetHandoffHistory";
pub(super) const CONTROL: &str = "/trogonai.teams.v1alpha1.TeamCollaborationService/ControlHandoff";
pub(super) const WORK: &str = "/trogonai.teams.v1alpha1.TeamWorkService/";
pub(super) const JOB: &str = "/trogonai.teams.v1alpha1.TeamJobService/";
pub(super) const CHANNEL: &str = "/trogonai.teams.v1alpha1.TeamChannelService/";
pub(super) const CHANNEL_METHODS: [&str; 8] = [
    "CreateChannel",
    "JoinChannel",
    "LeaveChannel",
    "ArchiveChannel",
    "PostToChannel",
    "AdvanceReaderCursor",
    "ReadChannel",
    "ListChannels",
];
