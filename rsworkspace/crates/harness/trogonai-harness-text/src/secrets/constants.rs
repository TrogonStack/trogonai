pub(super) const PLACEHOLDER: &str = "[redacted]";

pub(super) const SECRET_PREFIXES: [&str; 12] = [
    "OPENAI_API_KEY=",
    "ANTHROPIC_API_KEY=",
    "AI_GATEWAY_API_KEY=",
    "VERCEL_OIDC_TOKEN=",
    "GITHUB_TOKEN=",
    "AWS_SECRET_ACCESS_KEY=",
    "DATABASE_URL=",
    "SECRET_KEY=",
    "API_KEY=",
    "TOKEN=",
    "PASSWORD=",
    "PRIVATE_KEY=",
];

pub(super) const INLINE_PREFIXES: [&str; 7] = [
    "sk-",
    "sk_live_",
    "pk_live_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "Bearer ",
];

pub(super) const GITHUB_PREFIXES: [&[u8]; 5] = [b"ghp_", b"gho_", b"ghu_", b"ghs_", b"ghr_"];

pub(super) const AWS_PREFIXES: [&[u8]; 6] = [b"AKIA", b"ASIA", b"AIDA", b"AGPA", b"AROA", b"ANPA"];
