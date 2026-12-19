/** Bounded lease resources shared by Darwin worker SDK create, restore, and CLI create. */
export const DARWIN_WORKER_CPU_SECONDS = 60;
export const DARWIN_WORKER_MEMORY_MIB = 512;
export const DARWIN_WORKER_WORKING_DIR = '/tmp';
export const DARWIN_WORKER_NETWORK_POLICY = 'deny-all';

export function darwinWorkerSpec(image) {
  return {
    image: { kind: 'registry', reference: image },
    workspace: { empty: {} },
    working_dir: DARWIN_WORKER_WORKING_DIR,
    env: {},
    cpu_seconds: DARWIN_WORKER_CPU_SECONDS,
    memory_mib: DARWIN_WORKER_MEMORY_MIB,
  };
}

export function darwinWorkerCreateCliFlags() {
  return [
    '--cpu-seconds',
    String(DARWIN_WORKER_CPU_SECONDS),
    '--memory-mib',
    String(DARWIN_WORKER_MEMORY_MIB),
    '--working-dir',
    DARWIN_WORKER_WORKING_DIR,
  ];
}
