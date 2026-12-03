import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const [packagePath, url, project, repository, viewer, app] = process.argv.slice(2);
const require = createRequire(join(packagePath, "package.json"));
assert.equal(require("@vercel/board/package.json").version, "0.57.0");

const { board } = await import(pathToFileURL(require.resolve("@vercel/board")));
const { conformance } = await import(
  pathToFileURL(require.resolve("@vercel/board/conformance"))
);
// The Node default ignores board({ fetch }) when BOARD_URL selects HTTP.
// Use the same HTTP backend bundled with the pinned CLI to forward per-check headers.
const { o: http, u: connect } = await import(
  pathToFileURL(join(packagePath, "dist/server-BSexF7Bk.mjs"))
);

const token = process.env.BOARD_TOKEN;
function withHeaders(extra = {}) {
  const transport = connect(url, {
    token,
    fetch(input, init) {
      const headers = new Headers(init?.headers);
      for (const [name, value] of Object.entries(extra)) headers.set(name, value);
      return fetch(input, { ...init, headers });
    },
  });
  return board({ backend: http(url, { fetch: transport.fetch }) });
}

const report = await conformance(withHeaders(), { withHeaders, principals: { project, repository, viewer, app } });
process.stdout.write(JSON.stringify(report));
process.exitCode = report.ok ? 0 : 1;
