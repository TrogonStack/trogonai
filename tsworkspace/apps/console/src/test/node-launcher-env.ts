// Under Bazel, process.execPath is the rules_js node launcher, a script that
// reads its own JS_BINARY__ variables to find the real binary. A child spawned
// with a minimal environment must keep them, or the launcher exits 1.
export const nodeLauncherEnv: Record<string, string> = Object.fromEntries(
  Object.entries(process.env).filter(
    (entry): entry is [string, string] => entry[0].startsWith('JS_BINARY__') && entry[1] !== undefined,
  ),
);
