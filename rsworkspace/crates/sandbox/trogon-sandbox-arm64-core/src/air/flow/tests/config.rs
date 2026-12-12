use std::path::PathBuf;
use trogon_std::env::ReadEnv;

pub(super) struct ShaderOutputConfig {
    pub triangle: Option<PathBuf>,
    pub reverse_triangle: Option<PathBuf>,
    pub chain: Option<PathBuf>,
}

impl ShaderOutputConfig {
    pub(super) fn from_env<E: ReadEnv>(env: &E) -> Self {
        Self {
            triangle: env.var_os("AIR_TRIANGLE_SHADER_OUTPUT").map(PathBuf::from),
            reverse_triangle: env.var_os("AIR_TRIANGLE_REVERSE_SHADER_OUTPUT").map(PathBuf::from),
            chain: env.var_os("AIR_TRIANGLE_CHAIN_SHADER_OUTPUT").map(PathBuf::from),
        }
    }
}
