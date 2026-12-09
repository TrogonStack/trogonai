/// One watcher delivery that exhausted its retries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeadLetter {
    /// Names the delivery: board, watcher, registration, and feed cursor.
    pub delivery_id: String,
    pub board: String,
    pub watcher: String,
    pub cursor: String,
    pub attempts: u32,
}
