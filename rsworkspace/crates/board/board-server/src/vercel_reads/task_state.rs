use board_runtime::thread_history::ThreadHistory;
use chrono::Utc;

pub(super) fn state(history: &ThreadHistory) -> Option<&'static str> {
    state_at(history, u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0))
}

pub(super) fn state_at(history: &ThreadHistory, now: u64) -> Option<&'static str> {
    history.state.task.as_ref().map(|task| task.queue_state_at(now))
}
