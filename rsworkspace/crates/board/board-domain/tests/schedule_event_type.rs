use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use board_domain::schedule::ScheduleEvent;
use buffa::MessageName;
use trogon_decider::EventType;
use trogonai_board_coordination_proto::schedules::v1;

struct CountingAllocator;

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.set(ALLOCATIONS.get() + 1);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[test]
fn schedule_event_type_lookup_does_not_allocate() -> Result<(), Box<dyn std::error::Error>> {
    let event = ScheduleEvent::Delivered {
        due_at_ms: 100,
        message_id: Some("message-1".to_owned()),
    };
    let before = ALLOCATIONS.get();
    let name = event.event_type()?;
    let allocations = ALLOCATIONS.get() - before;

    assert_eq!(name, v1::Delivered::FULL_NAME);
    assert_eq!(allocations, 0, "looking up a type should only inspect the variant");
    Ok(())
}
