use board_domain::{
    task::{TaskCommand, VercelTaskCommand},
    thread::ThreadAction,
};

pub(crate) fn changes_dependencies(action: &ThreadAction) -> bool {
    matches!(
        action,
        ThreadAction::CreateTask { .. }
            | ThreadAction::StartVercelTask { .. }
            | ThreadAction::Task {
                command: TaskCommand::SetNeeds { .. },
                ..
            }
            | ThreadAction::VercelTask {
                command: VercelTaskCommand::SetNeeds { .. },
                ..
            }
    )
}
