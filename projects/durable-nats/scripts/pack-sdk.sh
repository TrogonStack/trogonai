#!/usr/bin/env bash
# Build only the selected Git revision so that stale dist files cannot enter a package.
set -euo pipefail
root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
revision=$(git -C "$root" rev-parse --verify "${1:-HEAD}^{commit}")
sdk=projects/durable-nats/sdks/ts
output=$(pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git -C "$root" archive "$revision:$sdk" | tar -xf - -C "$work"
cd "$work"
pnpm install --frozen-lockfile --ignore-scripts >&2
pnpm run build >&2
npm pack --ignore-scripts --json > receipt.json
node --input-type=module - "$revision" "$output" <<'JS'
import { execFileSync } from "node:child_process";
import { readFileSync, copyFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createHash } from "node:crypto";

const [, , revision, output] = process.argv;
const [{ filename, name, version, integrity }] = JSON.parse(readFileSync("receipt.json", "utf8"));
const digest = createHash("sha512").update(readFileSync(filename)).digest("base64");
if (integrity !== "sha512-" + digest) throw new Error("Package integrity mismatch");
const file = join(output, filename);
const pnpm = execFileSync("pnpm", ["--version"], { encoding: "utf8" }).trim();
const manifest = {
  revision,
  filename,
  name,
  version,
  integrity,
  node: process.version,
  pnpm,
  platform: process.platform,
  arch: process.arch,
};
copyFileSync(filename, file);
writeFileSync(file + ".json", JSON.stringify(manifest, null, 2) + "\n");
console.log(file);
JS
