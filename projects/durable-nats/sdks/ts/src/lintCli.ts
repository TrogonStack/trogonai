#!/usr/bin/env node
import { formatFinding, lintPaths } from "./lint.js";

const args = process.argv.slice(2);
const strict = args.includes("--strict");
const paths = args.filter((a) => !a.startsWith("--"));

if (args.includes("--help") || paths.length === 0) {
  console.log("usage: durable-nats-lint [--strict] <file-or-directory>...");
  process.exit(paths.length === 0 && !args.includes("--help") ? 2 : 0);
}

const findings = lintPaths(paths);
for (const finding of findings) console.log(formatFinding(finding));
process.exit(strict && findings.length > 0 ? 1 : 0);
