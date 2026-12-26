/// Tells which messages come with raw bytes after them, so bytes behind any other message are refused.
pub trait PayloadCarrier {
    fn carries_payload(&self) -> bool;
}
