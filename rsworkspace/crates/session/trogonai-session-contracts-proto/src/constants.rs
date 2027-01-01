/// Every file of this crate's contracts, as a JSON `FileDescriptorSet`.
pub const FILE_DESCRIPTOR_SET_JSON: &[u8] = include_bytes!("gen/contracts.json");

/// The session plan and agent files only, as a JSON `FileDescriptorSet`.
pub const PLAN_DESCRIPTOR_SET_JSON: &[u8] = include_bytes!("gen/plan-contracts.json");
