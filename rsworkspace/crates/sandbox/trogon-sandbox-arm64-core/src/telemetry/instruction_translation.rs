use std::cell::Cell;

thread_local! {
    static WALKS: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn record_walk() {
    WALKS.with(|count| count.set(count.get() + 1));
}

pub(crate) fn walks() -> u64 {
    WALKS.with(Cell::get)
}
