//! The worker binary over a real NATS server: against a host that does what a test tells it to, and against the real
//! host and guest.

mod conformance_tests;
mod constants;
mod doctor_tests;
mod fake_host_tests;
mod fence_tests;
mod host_program;
mod lifecycle_tests;
mod real_guest_file_tests;
mod real_guest_tests;
mod support;
