const executionModes = new Set(['native', 'wasm']);

export function darwinExecutionMode(env = process.env) {
  const mode = env.SANDBOX_DARWIN_MODE ?? 'native';
  if (!executionModes.has(mode)) {
    throw new Error(`SANDBOX_DARWIN_MODE must be native or wasm, got ${mode}`);
  }
  return mode;
}

export function darwinGuest(env = process.env) {
  return {
    os: 'darwin',
    architecture: 'arm64',
    execution_mode: darwinExecutionMode(env),
  };
}
