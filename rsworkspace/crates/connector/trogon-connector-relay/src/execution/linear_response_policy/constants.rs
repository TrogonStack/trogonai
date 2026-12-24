pub const LINEAR_RESPONSE_POLICY_ID: &str = "linear-graphql-json-v1";

pub const LINEAR_RESPONSE_POLICY_VERSION: u32 = 1;

pub const LINEAR_RESPONSE_POLICY_SHA256_BASE64: &str = "3HjLE/VZR9V0Oue3Dm5U3wqEWK7OTSuMBYb9SaUQ3R0=";

pub const LINEAR_RESPONSE_POLICY_SHA256: [u8; 32] = [
    0xdc, 0x78, 0xcb, 0x13, 0xf5, 0x59, 0x47, 0xd5, 0x74, 0x3a, 0xe7, 0xb7, 0x0e, 0x6e, 0x54, 0xdf, 0x0a, 0x84, 0x58,
    0xae, 0xce, 0x4d, 0x2b, 0x8c, 0x05, 0x86, 0xfd, 0x49, 0xa5, 0x10, 0xdd, 0x1d,
];

pub const LINEAR_RESPONSE_POLICY_BYTES: &[u8] =
    include_bytes!("../../../../../../../docs/public/connector-fixtures/linear-response-policy-v1.json");

pub const LINEAR_REQUEST_MEDIA_TYPE: &str = "application/json";

pub const LINEAR_REQUEST_METHOD: &str = "POST";

pub const LINEAR_REQUEST_PATH: &str = "/graphql";

pub const LINEAR_RESPONSE_MEDIA_TYPES: [&str; 2] = ["application/json", "application/graphql-response+json"];

pub const LINEAR_MAX_JSON_DEPTH: usize = 32;
