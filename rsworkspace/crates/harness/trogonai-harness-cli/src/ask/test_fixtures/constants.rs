//! Constants for the `ask::test_fixtures` module.

/// The static project context [`TestContextRegistryFixture`] hands back.
pub(crate) const TEST_REGISTRY_STATIC_CONTEXT: &str = "test registry static context";

/// The transient context [`TestContextRegistryFixture`] hands back.
pub(crate) const TEST_REGISTRY_TRANSIENT_CONTEXT: &str = "test registry transient context";

/// A decodable one pixel PNG, for runs that fit the image to a model.
pub(crate) const TINY_PNG: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\xf8\xcf\xc0\xf0\x1f\x00\x05\x00\x01\xff\x89\x99\x3d\x1d\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";
