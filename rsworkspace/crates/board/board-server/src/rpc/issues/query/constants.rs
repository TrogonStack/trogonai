use board_client::trogonai::board::v1alpha1 as api;

pub(super) const COLUMNS: [api::IssueStatus; 7] = [
    api::IssueStatus::Backlog,
    api::IssueStatus::Todo,
    api::IssueStatus::InProgress,
    api::IssueStatus::InReview,
    api::IssueStatus::Done,
    api::IssueStatus::NotPlanned,
    api::IssueStatus::Duplicate,
];
