import { watchdogMain } from "./liveHarness.ts";

const [recordPath, parentPid] = process.argv.slice(2);
if (!recordPath || !parentPid) {
  process.exit(2);
}

watchdogMain(recordPath, Number(parentPid))
  .then((code) => process.exit(code))
  .catch(() => process.exit(1));
