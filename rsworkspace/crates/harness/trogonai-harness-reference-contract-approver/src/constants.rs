/// The programs a check may run.
pub(crate) const ALLOWED_PROGRAMS: &[&str] = &[
    "cargo", "npm", "pnpm", "yarn", "pytest", "go", "make", "mvn", "gradle", "dotnet",
];

/// The most completion claims an approved draft may allow.
pub(crate) const MAX_ATTEMPTS: u8 = 5;
