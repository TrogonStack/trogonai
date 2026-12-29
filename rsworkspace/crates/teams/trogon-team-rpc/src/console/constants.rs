pub(super) const GET_TEAM: &str = "/trogonai.teams.v1alpha1.TeamService/GetTeam";
pub(super) const CREATE_TEAM: &str = "/trogonai.teams.v1alpha1.TeamService/CreateTeam";
pub(super) const ADD_MEMBER: &str = "/trogonai.teams.v1alpha1.TeamService/AddMember";
pub(super) const REMOVE_MEMBER: &str = "/trogonai.teams.v1alpha1.TeamService/RemoveMember";
pub(super) const MEMBERSHIP_METHODS: [&str; 3] = [CREATE_TEAM, ADD_MEMBER, REMOVE_MEMBER];
pub(super) const ACTIVITY: &str = "/trogonai.teams.v1alpha1.TeamCollaborationService/GetActivity";
pub(super) const REVIEW_CYCLE: &str = "/trogonai.teams.v1alpha1.TeamCollaborationService/GetReviewCycle";
pub(super) const HISTORY: &str = "/trogonai.teams.v1alpha1.TeamCollaborationService/GetHandoffHistory";
pub(super) const GET_ROUTES: &str = "/trogonai.teams.v1alpha1.TeamCollaborationService/GetDirectRoutes";
pub(super) const SET_ROUTES: &str = "/trogonai.teams.v1alpha1.TeamCollaborationService/SetDirectRoutes";
pub(super) const CONTROL: &str = "/trogonai.teams.v1alpha1.TeamCollaborationService/ControlHandoff";
pub(super) const ROLE: &str = "/trogonai.teams.v1alpha1.TeamRoleService/";
pub(super) const DELEGATION: &str = "/trogonai.teams.v1alpha1.TeamDelegationService/";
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
pub(super) const INPUT: &str = "/trogonai.teams.v1alpha1.TeamInputService/";
pub(super) use trogon_team_rpc::TEAM_INPUT_PERSON_METHODS as INPUT_METHODS;
pub(super) const TOOL_PERMISSION: &str = "/trogonai.teams.v1alpha1.TeamToolPermissionService/";
pub(super) use trogon_team_rpc::TEAM_TOOL_PERMISSION_PERSON_METHODS as TOOL_PERMISSION_METHODS;
