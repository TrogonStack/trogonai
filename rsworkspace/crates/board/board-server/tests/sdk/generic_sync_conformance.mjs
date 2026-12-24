import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const resolve = createRequire(join(process.argv[2], 'package.json')).resolve;
const { z } = await import(pathToFileURL(resolve('zod')));
const settings = z.object({
  package: z.string().min(1), url: z.string().url(), channel: z.string().min(1),
  mutate: z.string().url(), principal: z.string().min(1),
}).parse(Object.fromEntries(['package', 'url', 'channel', 'mutate', 'principal'].map((key, index) => [key, process.argv[index + 2]])));
const credentials = z.object({ BOARD_TOKEN: z.string().min(1), BOARD_MANAGER_TOKEN: z.string().min(1) }).safeParse(process.env);
if (!credentials.success) throw new Error('The fixture credential variables are required');
assert.equal(JSON.parse(readFileSync(resolve('@vercel/board/package.json'), 'utf8')).version, '0.57.0');
const { board } = await import(pathToFileURL(resolve('@vercel/board')));
const { conformance } = await import(pathToFileURL(resolve('@vercel/board/conformance')));
const { o: http, u: connect } = await import(pathToFileURL(join(settings.package, 'dist/server-BSexF7Bk.mjs')));
const identitySchema = z.object({ principal: z.string(), actor: z.string(), kind: z.string() }).passthrough();
const checkSchema = z.object({ group: z.string(), name: z.string(), status: z.enum(['passed', 'failed', 'skipped']), detail: z.string().optional() }).passthrough();
const reportSchema = z.object({ url: z.string(), checks: z.array(checkSchema), ok: z.boolean() }).passthrough();
const bindingSchema = z.object({ channel: z.string(), workload: z.string(), key: z.string(), external: z.string(), receipt: z.record(z.string(), z.json()) });
const bindings = [];
let marker;
let identity;

async function bodyOf(input, init) {
  try {
    if (init?.body !== undefined && init.body !== null) return await new Response(init.body).json();
    return input instanceof Request ? await input.clone().json() : null;
  } catch {
    return null;
  }
}

async function bindRun() {
  assert.equal(identity.principal, settings.principal);
  assert.ok(marker && /^[0-9a-f]{8}$/.test(marker), 'the unmodified kit must establish its run marker');
  const external = `conformance:${marker}`;
  if (bindings.some((binding) => binding.external === external)) return;
  const response = await fetch(settings.mutate, {
    method: 'POST',
    headers: { authorization: `Bearer ${credentials.data.BOARD_MANAGER_TOKEN}`, 'content-type': 'application/json' },
    body: JSON.stringify({ setConnectorSource: { bind: {
      channel: settings.channel, workloadId: settings.principal, key: 'conformance', externalChannel: external,
    } } }),
  });
  assert.ok(response.ok, `the fixture manager could not bind this exact run: ${response.status}`);
  const receipt = z.record(z.string(), z.json()).parse(await response.json());
  bindings.push(bindingSchema.parse({ channel: settings.channel, workload: settings.principal, key: 'conformance', external, receipt }));
}

function withHeaders(extra = {}) {
  const transport = connect(settings.url, {
    token: credentials.data.BOARD_TOKEN,
    async fetch(input, init) {
      const headers = new Headers(init?.headers);
      for (const [name, value] of Object.entries(extra)) headers.set(name, value);
      const method = init?.method ?? (input instanceof Request ? input.method : 'GET');
      const url = new URL(input instanceof Request ? input.url : input);
      const body = method === 'POST' ? await bodyOf(input, init) : null;
      const response = await fetch(input, { ...init, headers });
      if (response.ok && method === 'POST' && url.pathname.endsWith('/messages') && body?.channel === settings.channel) {
        const candidate = body?.labels?.conformance;
        if (typeof candidate === 'string' && /^[0-9a-f]{8}$/.test(candidate)) {
          assert.ok(marker === undefined || marker === candidate, 'one kit run must keep one marker');
          marker = candidate;
        }
      }
      if (response.ok && method === 'POST' && url.pathname.endsWith('/watchers') && body?.sync?.some((entry) => entry.key === 'conformance' && entry.platform === 'conformance')) {
        const registration = await response.clone().json();
        assert.equal(registration.owner, settings.principal);
        await bindRun();
      }
      return response;
    },
  });
  return board({ backend: http(settings.url, { fetch: transport.fetch }) });
}

const client = withHeaders();
identity = identitySchema.parse(await client.me());
assert.equal(identity.principal, settings.principal);
assert.equal(identity.actor, settings.principal);
assert.equal(identity.kind, 'deployment');
const report = reportSchema.parse(await conformance(client, { channel: settings.channel, withHeaders }));
const output = z.object({ identity: identitySchema, bindings: z.array(bindingSchema), report: reportSchema }).parse({ identity, bindings, report });
process.stdout.write(JSON.stringify(output));
process.exitCode = report.ok ? 0 : 1;
