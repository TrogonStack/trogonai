use super::IssueStatus;
#[test]
fn person_and_workload_assignment_preserve_review_and_closed_status() {
    for (source, human, worker) in [
        (IssueStatus::Backlog, IssueStatus::Todo, IssueStatus::InProgress),
        (IssueStatus::Todo, IssueStatus::Todo, IssueStatus::InProgress),
        (
            IssueStatus::InProgress,
            IssueStatus::InProgress,
            IssueStatus::InProgress,
        ),
        (IssueStatus::InReview, IssueStatus::InReview, IssueStatus::InReview),
        (IssueStatus::Done, IssueStatus::Done, IssueStatus::Done),
        (
            IssueStatus::NotPlanned,
            IssueStatus::NotPlanned,
            IssueStatus::NotPlanned,
        ),
    ] {
        let mut as_human = source.clone();
        let mut as_worker = source;
        as_human.on_assignment(false);
        as_worker.on_assignment(true);
        assert_eq!(as_human, human);
        assert_eq!(as_worker, worker);
    }
}
