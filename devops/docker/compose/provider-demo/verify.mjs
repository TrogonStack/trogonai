// Run only under check:provider-demo. The isolated test image supplies the issuer.
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { get } from 'node:http';
import { request } from 'node:https';
import { join } from 'node:path';

import { startBridge } from './codex-bridge.mjs';
import { workerRequest } from './codex.mjs';
import { readSpans, verifyCodex, verifyConsole, verifyDiscovery, verifyWorkers } from './verify-traces.mjs';

const env = process.env;
if (!/^trogonai-provider-demo-check-[a-z0-9]+$/.test(env.COMPOSE_PROJECT_NAME))
  throw new Error('Expected an isolated Compose project');
const compose = [
  'compose',
  '-f',
  join(import.meta.dirname, 'compose.yaml'),
  '-f',
  join(import.meta.dirname, 'check.yaml'),
];
const origin = 'https://localhost:' + env.TROGONAI_LOCAL_CONSOLE_PORT;
const ca = readFileSync(join(env.CAROOT, 'rootCA.pem'));

function check(value, message) {
  if (!value) throw new Error(message);
}

function run(args, input) {
  const result = spawnSync('docker', [...compose, ...args], {
    input,
    encoding: 'utf8',
    stdio: ['pipe', 'pipe', 'inherit'],
  });
  check(result.status === 0, 'Compose operation failed');
  return result.stdout;
}

function restart() {
  run(['down']);
  run(['up', '-d', '--no-build', '--wait', '--wait-timeout', '90']);
}

function call(path, cookie = '', fields, expected = 200, accept = 'application/json') {
  const body = fields && new URLSearchParams(fields).toString();
  return new Promise((resolve, reject) => {
    const req = request(
      origin + path,
      {
        method: body ? 'POST' : 'GET',
        agent: false,
        family: 4,
        ca,
        signal: AbortSignal.timeout(45000),
        headers: {
          Origin: origin,
          Cookie: cookie,
          Accept: accept,
          'Content-Type': 'application/x-www-form-urlencoded',
        },
      },
      (res) => {
        let text = '';
        res.setEncoding('utf8');
        res.on('data', (chunk) => {
          text += chunk;
        });
        res.on('error', reject);
        res.on('end', () => {
          if (res.statusCode !== expected) {
            reject(new Error('Unexpected HTTP ' + res.statusCode + ' for ' + path.split('?')[0]));
            return;
          }
          try {
            resolve({
              binding: res.headers['set-cookie']?.[0]?.split(';')[0],
              location: res.headers.location,
              data: accept === 'text/event-stream' ? readTestStream(res, text) : text ? JSON.parse(text) : {},
            });
          } catch {
            reject(new Error('Bad test response'));
          }
        });
      },
    );
    req.on('error', reject);
    req.end(body);
  });
}

function readTestStream(res, text) {
  check(res.headers['content-type'] === 'text/event-stream; charset=utf-8', 'Expected Console event stream');
  const frames = text.split('\n\n');
  check(frames.pop() === '' && frames.length === 2, 'Expected two complete Console events');
  const [delta, completed] = frames;
  check(delta === 'event: delta\ndata: {"text":"ready"}', 'Missing text delta');
  const prefix = 'event: completed\ndata: ';
  check(completed.startsWith(prefix), 'Missing completed response');
  const answer = JSON.parse(completed.slice(prefix.length));
  check(answer.trace?.inputTokens === 1 && answer.trace?.outputTokens === 1, 'Missing token counts');
  return answer;
}

// The web bridge pins the real issuer. Use the backend socket to visit the simulated issuer
// and complete the resulting OAuth callback through the actual published loopback port.
async function chatgpt(browser) {
  const authorize = `
    import { managedLocal } from './src/server/managed-local.ts';
    let cookie = '';
    for await (const part of process.stdin) cookie+=part;
    const port = process.env.TROGONAI_LOCAL_CONSOLE_PORT;
    const backend = managedLocal(process.env.HOME+'/.local/share/trogonai/console/backend-'+port+'.sock','https://localhost:'+port);
    const start = await backend.request('/auth/chatgpt/connect','slot=personal&intent=register&deployment=trogonai.local',cookie);
    const url = new URL(start.headers.get('location'));
    if (url.hostname !== '127.0.0.1') process.exit(1);
    const result = await fetch(url,{redirect:'manual'});
    process.stdout.write(result.headers.get('location'));
  `;
  const callback = new URL(run(['exec', '-T', 'backend', 'node', '--input-type=module', '-e', authorize], browser));
  check(callback.origin === 'http://127.0.0.1:' + env.PROVIDER_PERSONAL_CALLBACK_PORT, 'Wrong callback origin');
  const location = await new Promise((resolve, reject) => {
    get(callback, { signal: AbortSignal.timeout(5000) }, (res) => {
      res.resume();
      resolve(res.headers.location);
    }).on('error', reject);
  });
  const receipt = new URL(location);
  check(receipt.origin === origin, 'Wrong receipt origin');
  await call(receipt.pathname + receipt.search, browser, undefined, 303);
  await call(receipt.pathname + receipt.search, browser, undefined, 400);
}
const personal = { slot: 'personal' };
const work = { slot: 'work' };
const plan = (binding) => call('/auth/chatgpt/status', binding, personal);
const router = (binding) => call('/auth/provider/status', binding, work);
async function connectRouter(browser) {
  const consent = await call('/auth/provider/connect', browser, work, 303);
  const state = new URL(consent.location).searchParams.get('state');
  check(state, 'Expected OAuth state');
  await call('/auth/provider/callback?' + new URLSearchParams({ state, code: 'simulated' }), browser, undefined, 303);
  const { data } = await router(browser);
  check(data.state === 'active', 'OpenRouter activation failed');
  return data;
}

// Compare the UI's source + sequence pairs with the broker's own inventory.
// No subjects, event contents or account identifiers leave the test stack.
function inventory(slot) {
  const accounts = slot === 'policy' ? ['console'] : ['gateway' + slot, 'broker' + slot];
  return JSON.parse(
    run(
      ['exec', '-T', 'backend', 'node', '--input-type=module'],
      `
    const js = await (await fetch('http://127.0.0.1:8222/jsz?accounts=true&streams=true')).json();
    const streams = js.account_details.filter(a => ${JSON.stringify(accounts)}.includes(a.name))
      .flatMap(a => a.stream_detail ?? []).filter(s => !s.name.startsWith('KV_'));
    process.stdout.write(JSON.stringify(Object.fromEntries(streams.map(s => [s.name, s.state.last_seq]))));
  `,
    ),
  );
}

async function ledger(path, browser, account, slot, lower = {}, betweenPages) {
  const expected = inventory(slot);
  const rows = [];
  let cursor;
  let total;
  do {
    const { data } = await call(path, browser, { ...account, ...(cursor && { cursor }) });
    total ??= data.total;
    check(data.total === total && data.events.length > 0 && data.events.length <= 25, 'Expected stable ledger pages');
    rows.push(...data.events);
    check(rows.length <= total, 'Expected bounded ledger pages');
    if (!cursor && betweenPages) {
      check(data.next, 'Expected multiple ledger pages');
      await betweenPages(data.next);
    }
    cursor = data.next;
  } while (cursor);
  check(total === rows.length, 'Expected all recorded events');
  const remaining = { ...expected };
  let previous = Infinity;
  for (const row of rows) {
    const recorded = Date.parse(row.occurredAt);
    check(recorded <= previous, 'Expected newest events first');
    previous = recorded;
    check(row.position === String(remaining[row.source]--), 'Expected contiguous stream positions');
    check(row.event !== 'UnknownEvent', 'Expected a known event in ' + row.source);
  }
  check(
    Object.keys(remaining).length === 11 &&
      Object.hasOwn(remaining, 'MODEL_EGRESS') &&
      Object.hasOwn(remaining, 'PROVIDER_CLAIMS') &&
      Object.hasOwn(remaining, 'MODEL_PERMISSIONS') &&
      Object.entries(remaining).every(([source, count]) => count === (lower[source] ?? 0)),
    'Expected exact event store coverage',
  );
  const text = JSON.stringify(rows);
  check(
    ![account.connectionId, 'private provider detail', 'fixture-', 'simulated-rotated-response'].some((value) =>
      text.includes(value),
    ),
    'Expected redacted ledger',
  );
  return rows;
}

function ownerControl(status, ...args) {
  const result = run(
    ['exec', '-T', 'backend', 'node', '--input-type=module', '-', ...args],
    readFileSync(join(import.meta.dirname, 'owner.mjs')),
  );
  check(result === String(status), 'Expected private owner control HTTP ' + status);
}

function worker(
  agent,
  expected,
  operation,
  key = crypto.randomUUID(),
  model = 'gpt-6',
  authentication = 'gateway',
  fixture = 'demo',
) {
  // Invoke an isolated, unprivileged Compose service. It has no network, Console
  // volume, browser session or operator socket. Report only assertions.
  const script = `
    import { request } from 'node:http';
    import { existsSync } from 'node:fs';
    import { identity } from '/app/identity.mjs';
    const [operation, key, model, authentication, fixture] = process.argv.slice(2);
    if (existsSync('/tmp/trogonai-owner/control.sock') || existsSync('/home/node/.local/share/trogonai/console')) process.exit(2);
    const prompt = operation === 'responses';
    const path = prompt ? '/v1/responses' : operation === 'models' ? '/v1/models' : operation;
    const body = prompt ? JSON.stringify({
      model, stream:true, store:false, instructions:'keep native fields',
      input:[{role:'user',content:[{type:'input_text',text:fixture}]}]
    }) : undefined;
    const headers = prompt ? {'Content-Type':'application/json','Idempotency-Key':key} : {};
    if (authentication !== 'absent') {
      const token = authentication === 'malformed' ? 'invalid' :
        await identity(authentication === 'wrong-audience' ? 'spiffe://provider.test/connector-control' : undefined);
      headers.Authorization = 'Bearer ' + token;
    }
    const req = request({socketPath:'/run/trogonai-services/gateway.sock', path,
      method:prompt?'POST':'GET', agent:false, signal:AbortSignal.timeout(30000),
      headers},
      (res) => {
        if (fixture === 'fixture-cancel') {
          res.once('data', () => {
            process.stdout.write(String(res.statusCode));
            res.destroy();
          });
          return;
        }
        let output='';
        res.on('data',part=>{output+=part;});
        res.on('end',()=>{
          const ok = res.statusCode !== 200 || (prompt ?
            res.headers['content-type']?.startsWith('text/event-stream') &&
              output.includes('response.output_text.delta') &&
              output.includes('response.completed') === (fixture === 'demo') &&
              output.includes('usage_limit_reached') === (fixture === 'fixture-stream-limit') :
            JSON.parse(output).data[0].id === 'gpt-6');
          if(!ok || res.headers['set-cookie'] || res.headers.authorization) process.exit(3);
          process.stdout.write(String(res.statusCode));
        });
      });
    req.end(body);
  `;
  const result = run(
    [
      'run',
      '--rm',
      '--no-deps',
      '-T',
      agent === 'worker-a' ? 'worker' : agent,
      operation,
      key,
      model,
      authentication,
      fixture,
    ],
    script,
  );
  check(
    result === String(expected),
    'Expected service ' + agent + ' ' + operation + ' (' + authentication + ') HTTP ' + expected + ', got ' + result,
  );
}

async function checkCodexBridge(expected) {
  const model = 'gpt-6';
  let prefix;
  const bridge = await startBridge({
    model,
    forward: (request) =>
      workerRequest('worker-c', request, (lookup) => {
        prefix = lookup;
      }),
  });
  try {
    const response = await fetch(bridge.baseUrl + '/responses', {
      method: 'POST',
      headers: {
        Authorization: 'Bearer ' + bridge.token,
        'Content-Type': 'application/json',
        traceparent: '00-' + 'a'.repeat(32) + '-' + 'b'.repeat(16) + '-01',
        'x-trogonai-trace': 'a'.repeat(32),
        'x-trogonai-client': 'private',
      },
      body: JSON.stringify({
        model,
        stream: true,
        store: false,
        input: [{ role: 'user', content: [{ type: 'input_text', text: 'demo' }] }],
      }),
      signal: AbortSignal.timeout(30000),
    });
    check(response.status === expected, 'Expected Codex bridge HTTP ' + expected + ', received ' + response.status);
    const body = await response.text();
    if (expected === 200) {
      check(
        response.headers.get('content-type') === 'text/event-stream' &&
          body.includes('response.output_text.delta') &&
          body.includes('response.completed'),
        'Expected a native Codex stream',
      );
    } else check(!body.includes('ready'), 'Unexpected response after worker withdrawal');
    check(!response.headers.has('x-trogonai-trace') && prefix !== 'a'.repeat(16), 'Untrusted bridge trace context');
  } finally {
    await bridge.close();
  }
  return verifyCodex(run, prefix, expected);
}

function streamFromWorker() {
  const root = join(import.meta.dirname, '../../../..');
  const task = join(root, '.config/mise/tasks/provider-demo/responses');
  const result = spawnSync('bash', [task, 'worker-a'], {
    env: { ...env, MISE_PROJECT_ROOT: root },
    encoding: 'utf8',
    input: JSON.stringify({
      model: 'gpt-6',
      stream: true,
      store: false,
      input: [{ role: 'user', content: [{ type: 'input_text', text: 'fixture-generic-stream' }] }],
    }),
  });
  check(result.status === 0, 'Worker streaming task failed');
  const frames = result.stdout.split('\n\n');
  check(frames.pop() === '' && frames.length === 3, 'Expected native stream from worker');
  const data = frames.map((frame) => JSON.parse(frame.replace(/^data: /, '')));
  check(
    data[0].type === 'response.created' &&
      data[1].type === 'response.output_text.delta' &&
      data[1].delta === 'ready' &&
      data[2].type === 'response.completed' &&
      data[2].response.status === 'completed',
    'Expected native Responses events',
  );
}

function updateService(...args) {
  const root = join(import.meta.dirname, '../../../..');
  const task = join(root, '.config/mise/tasks/provider-demo/service');
  return spawnSync('bash', [task, ...args], {
    env: { ...env, MISE_PROJECT_ROOT: root },
    stdio: 'pipe',
  }).status;
}

function assign(...args) {
  check(updateService(...args) === 0, 'Expected worker policy to be saved');
}

function rejectLegacyAssignment() {
  check(updateService('10001', 'personal', 'models') === 2, 'Expected CLI to reject numeric UID');
  // Bypass the CLI to verify the backend also rejects the former owner form.
  const result = run(
    ['exec', '-T', 'backend', 'node', '--input-type=module'],
    `
      import { request } from 'node:http';
      const req = request({
        socketPath: '/tmp/trogonai-owner/control.sock', path: '/service', method: 'POST',
        headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
        agent: false, signal: AbortSignal.timeout(5000),
      }, (res) => {
        res.resume();
        process.stdout.write(String(res.statusCode));
      });
      req.end('uid=10001&slot=personal&access=models');
    `,
  );
  check(result === '400', 'Expected backend to reject numeric UID');
}

function rejectUnregisteredWorkers() {
  // SPIRE must match both Unix selectors before issuing a worker identity.
  for (const user of ['10004:1000', '10001:1002']) {
    const result = run(
      ['run', '--rm', '--no-deps', '-T', '--user', user, 'worker'],
      `
        import { identity } from '/app/identity.mjs';
        await identity().catch(() => process.stdout.write('denied'));
      `,
    );
    check(result === 'denied', 'Expected SPIRE to withhold identity from an unregistered workload');
  }
}

function discoverWithoutConsole() {
  run(['stop', 'console']);
  const initial = inventory(0);
  const baseline = inventory('policy');
  rejectLegacyAssignment();
  worker('worker-a', 403, 'models');
  rejectUnregisteredWorkers();
  ownerControl(409, 'service', 'worker-a', 'work', 'models');
  assign('worker-a', 'personal', 'models');
  const firstAssignment = inventory('policy');
  check(firstAssignment.AUDIT > baseline.AUDIT, 'Expected a denied worker decision in the platform audit stream');
  assign('worker-a', 'personal', 'models');
  check(
    inventory('policy').AGENT_CONNECTION_PERMISSIONS === firstAssignment.AGENT_CONNECTION_PERMISSIONS,
    'Expected repeated assignment to preserve the permission revision',
  );
  for (const mode of ['absent', 'malformed', 'wrong-audience']) {
    worker('worker-a', 401, 'models', undefined, undefined, mode);
  }
  worker('worker-b', 403, 'models');
  worker('worker-a', 403, 'responses');
  worker('worker-a', 404, '/unlock');
  worker('worker-a', 404, '/auth/chatgpt/disconnect');
  const inventoryCache = inventory(0);
  check(
    Object.entries(initial).every(([stream, position]) => inventoryCache[stream] === position),
    'Expected denied workers to leave the account unchanged',
  );
  const denied = inventory('policy');
  check(denied.AUDIT >= firstAssignment.AUDIT + 5, 'Expected failed authentication and authorization decisions');
  worker('worker-a', 200, 'models');
  check(inventory('policy').AUDIT === denied.AUDIT + 1, 'Expected one stored allow before discovery');
  const discovered = inventory(0);
  check(
    discovered.SECRETS_CREDENTIAL_HISTORY > initial.SECRETS_CREDENTIAL_HISTORY,
    'Expected on-demand OAuth refresh without a Console',
  );
  worker('worker-a', 200, 'models');
  check(
    inventory(0).SECRETS_CREDENTIAL_HISTORY === discovered.SECRETS_CREDENTIAL_HISTORY,
    'Expected no extra OAuth refresh',
  );
  assign('worker-a', 'off');
  worker('worker-a', 403, 'models');
  assign('worker-a', 'personal', 'responses', 'gpt-6');
  worker('worker-a', 403, 'models');
  worker('worker-a', 403, 'responses', crypto.randomUUID(), 'other');
  assign('worker-b', 'personal', 'models');
  ownerControl(204, 'verify-audit', 'personal');
  run(['up', '-d', '--no-build', '--no-deps', '--wait', 'console']);
  console.log('Verified SPIRE authentication, audience, isolated permissions, unattended refresh and withdrawal.');
}

async function unlockSavedAccount(owner, history, account, turn) {
  const before = await ledger(history, owner, account, 0);
  const baseline = inventory(0);
  ownerControl(204, 'expire', 'personal');
  await call(history, owner, account, 403);
  const key = crypto.randomUUID();
  worker('worker-a', 200, 'responses', key);
  worker('worker-a', 409, 'responses', key);
  assign('worker-c', 'personal', 'both', 'gpt-6');
  worker('worker-c', 200, 'models');
  const codexInvocation = await checkCodexBridge(200);
  assign('worker-c', 'off');
  check(!(await checkCodexBridge(403)), 'Denied Codex request reached the relay');
  console.log('Verified the Codex bridge with a permitted worker and after access was withdrawn.');
  worker('worker-c', 403, 'models');
  const served = inventory(0);
  check(
    served.BROKER_TEST_EXECUTORS === baseline.BROKER_TEST_EXECUTORS,
    'Expected browser expiry to leave the running executor unchanged',
  );
  ownerControl(204, 'expire-executor', 'personal');
  worker('worker-b', 200, 'models');
  check(
    inventory(0).BROKER_TEST_EXECUTORS === served.BROKER_TEST_EXECUTORS + 1,
    'Expected authorized worker to replace an expired executor without a browser',
  );
  const expired = await plan(owner);
  check(
    expired.binding &&
      expired.binding !== owner &&
      expired.data.state === 'locked' &&
      /^[0-9a-f]{24}$/.test(expired.data.requestId) &&
      !expired.data.connectionId &&
      !expired.data.models,
    'Expected a new, unapproved browser after session expiry',
  );
  await call('/auth/chatgpt/unlock', expired.binding, { ...personal, requestId: expired.data.requestId }, 404);
  await call(history, expired.binding, account, 409);
  await call('/auth/chatgpt/models', expired.binding, account, 409);
  await call('/auth/chatgpt/test', expired.binding, turn, 409);
  await call('/auth/chatgpt/disconnect', expired.binding, account, 409);
  await call(
    '/auth/chatgpt/connect',
    expired.binding,
    { ...personal, intent: 'reconnect', deployment: 'trogonai.local' },
    409,
  );
  run(['down']);
  run(['up', '-d', '--no-build', '--wait', '--wait-timeout', '90', 'backend']);
  const cold = inventory(0);
  const priorTraces = readSpans(run);
  check(
    cold.BROKER_TEST_EXECUTORS === served.BROKER_TEST_EXECUTORS + 1 &&
      cold.SECRETS_CREDENTIAL_HISTORY === baseline.SECRETS_CREDENTIAL_HISTORY,
    'Expected no new executor or OAuth refresh on startup with an expired browser',
  );
  worker('worker-c', 403, 'responses');
  worker('worker-a', 403, 'models');
  worker('worker-a', 409, 'responses', key);
  const denied = inventory(0);
  check(
    Object.entries(cold).every(([stream, position]) => denied[stream] === position),
    'Expected denied and duplicate requests to leave the cold backend idle',
  );
  streamFromWorker();
  worker('worker-b', 200, 'models');
  for (const fixture of ['fixture-stream-limit', 'fixture-truncated']) {
    worker('worker-a', 200, 'responses', crypto.randomUUID(), 'gpt-6', 'gateway', fixture);
  }
  const beforeCancel = inventory(0).CONNECTOR_RELAY_JOURNAL;
  worker('worker-a', 200, 'responses', crypto.randomUUID(), 'gpt-6', 'gateway', 'fixture-cancel');
  await verifyWorkers(run, priorTraces);
  console.log(
    'Verified worker traces, correlated logs and metrics for successful, denied, duplicate, failed, truncated and cancelled requests.',
  );
  // Reader cancellation can finish the HTTP trace before the relay journals
  // its terminal event. Wait for claim, acceptance, send intent and terminal
  // before taking the exact baseline for a browser unlock.
  const deadline = performance.now() + 15000;
  let serviceHistory = inventory(0);
  while (serviceHistory.CONNECTOR_RELAY_JOURNAL < beforeCancel + 4 && performance.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 200));
    serviceHistory = inventory(0);
  }
  check(serviceHistory.CONNECTOR_RELAY_JOURNAL === beforeCancel + 4, 'Cancelled relay did not settle exactly once');
  check(
    serviceHistory.BROKER_TEST_EXECUTORS === cold.BROKER_TEST_EXECUTORS + 1 &&
      serviceHistory.SECRETS_CREDENTIAL_HISTORY === baseline.SECRETS_CREDENTIAL_HISTORY,
    'Expected one shared executor on demand after headless restart',
  );
  run(['up', '-d', '--no-build', '--no-deps', '--wait', 'console']);
  console.log('Verified native streaming after browser expiry and a cold backend restart with no Console or unlock.');
  ownerControl(409, 'unlock', 'personal', expired.data.requestId);
  const { binding, data } = await plan();
  check(
    binding &&
      binding !== expired.binding &&
      binding !== owner &&
      data.state === 'locked' &&
      /^[0-9a-f]{24}$/.test(data.requestId) &&
      data.requestId !== expired.data.requestId,
    'Expected a fresh approval request for the saved account after restart',
  );
  const competing = await plan();
  check(
    competing.data.state === 'locked' &&
      competing.data.requestId !== data.requestId &&
      (await plan(binding)).data.requestId === data.requestId,
    'Expected one stable approval request per browser',
  );
  ownerControl(409, 'unlock', 'work', data.requestId);
  ownerControl(409, 'unlock', 'personal', '0'.repeat(24));
  await call(history, binding, account, 409);

  // Exercise the operator's command against this isolated project. Only the public selector is passed.
  const root = join(import.meta.dirname, '../../../..');
  const task = join(root, '.config/mise/tasks/provider-demo/unlock');
  const approved = spawnSync('bash', [task, 'personal', data.requestId], {
    env: { ...env, MISE_PROJECT_ROOT: root },
    stdio: 'ignore',
  });
  check(approved.status === 0, 'Expected operator approval to succeed');
  ownerControl(409, 'unlock', 'personal', data.requestId);
  ownerControl(409, 'unlock', 'personal', competing.data.requestId);
  await call(history, competing.binding, account, 409);
  const unlocked = inventory(0);
  for (const [stream, position] of Object.entries(serviceHistory)) {
    check(unlocked[stream] === position, 'Expected no account activity during browser unlock in ' + stream);
  }
  await call(history, owner, account, 403);
  await call(history, expired.binding, account, 403);
  const resumed = (await plan(binding)).data;
  check(
    resumed.state === 'active' && resumed.connectionId === account.connectionId && resumed.models?.[0] === 'gpt-6',
    'Expected the original ChatGPT connection and model list without another sign-in',
  );
  const reopened = await ledger(history, binding, account, 0);
  check(
    reopened.some(
      (row) =>
        row.source === 'CONNECTOR_RELAY_JOURNAL' &&
        Number(row.position) === beforeCancel + 4 &&
        row.event === 'InvocationTerminal',
    ),
    'Missing terminal event for cancelled stream',
  );
  const claimed = reopened.find((row) => row.event === 'InvocationClaimed' && row.correlation === codexInvocation);
  check(
    claimed && reopened.some((row) => row.event === 'InvocationTerminal' && row.relay === claimed.relay),
    'Codex lookup did not match the saved relay ledger after restart',
  );
  check(
    before.every((e, i) => JSON.stringify(e) === JSON.stringify(reopened.at(i - before.length))) &&
      inventory(0).SECRETS_CREDENTIAL_HISTORY === baseline.SECRETS_CREDENTIAL_HISTORY,
    'Expected the original ledger and unchanged OAuth credential after recovery',
  );
  restart();
  await call(history, owner, account, 403);
  const restored = await plan(binding);
  check(
    !restored.binding &&
      restored.data.state === 'active' &&
      restored.data.connectionId === account.connectionId &&
      restored.data.models?.[0] === 'gpt-6' &&
      inventory(0).SECRETS_CREDENTIAL_HISTORY === baseline.SECRETS_CREDENTIAL_HISTORY,
    'Expected only the approved browser to reopen the original connection after a second restart',
  );
  console.log('Verified browser expiry, restart and one-time owner approval without another sign-in or token refresh.');
  return binding;
}

async function exercise() {
  const { binding: owner } = await plan();
  const { binding: other } = await plan();
  const { binding: keyOwner } = await router();
  check(owner && other && owner !== other && keyOwner, 'Missing browser bindings');
  await chatgpt(owner);
  discoverWithoutConsole();
  const first = (await plan(owner)).data;
  check(first.state === 'active' && first.models?.[0] === 'gpt-6', 'ChatGPT activation or custody refresh failed');
  const key = await connectRouter(keyOwner);
  const history = '/auth/chatgpt/ledger';
  const keyHistory = '/auth/provider/ledger';
  const account = { ...personal, connectionId: first.connectionId };
  const before = await ledger(history, owner, account, 0);
  check(
    before.filter((row) => row.source === 'MODEL_PERMISSIONS' && row.event === 'ConnectionPermissionInitialized')
      .length === 2,
    'Expected owner delegation for each registered ChatGPT operation',
  );
  const grants = before.filter((row) => row.source === 'GRANTS');
  check(
    grants.length === 2 && grants.every((row) => row.operation === 'models'),
    'First discovery should only prepare and activate model-list access',
  );
  await call(history, '', account, 403);
  await call(history, other, account, 409);
  await call(history, owner, { ...account, ...work }, 409);
  await call(history, owner, { ...account, connectionId: key.connectionId }, 409);
  console.log('Activated both simulated providers, verified model discovery and refresh.');
  const rejected = await call(
    '/auth/chatgpt/test',
    owner,
    { ...account, model: 'gpt-6', prompt: 'fixture-unauthorized' },
    401,
  );
  check(
    rejected.data.error === 'auth-recovered' &&
      rejected.data.trace?.httpStatus === 401 &&
      rejected.data.trace?.via === 'llm-gateway' &&
      !JSON.stringify(rejected.data).includes('private provider detail'),
    'Expected a redacted authentication result for the original prompt',
  );
  const recovered = await ledger(history, owner, account, 0);
  const changes = recovered.slice(0, recovered.length - before.length);
  const invocations = changes.filter((row) => row.event === 'InvocationClaimed');
  check(
    invocations.length === 2 &&
      invocations[1].operation === 'responses' &&
      invocations[0].operation === 'models' &&
      changes.filter((row) => row.event === 'CredentialRefreshCommitted').length === 1 &&
      changes.filter((row) => row.outcome === 'replacement' && row.operation === 'models').length === 1 &&
      (await plan(owner)).data.connectionId === account.connectionId,
    'Expected one rejected prompt and one separately authorized read with no prompt replay',
  );
  console.log('Verified rejected prompt recovery through custody and a single model-list check.');
  await verifyConsole(run, [[rejected.data.trace, 'unauthorized']], recovered);
  await verifyDiscovery(
    run,
    first.traces.find((trace) => trace.operation === 'models'),
  );
  const preRestart = inventory(0);
  restart();
  check(
    readSpans(run).some((s) => s.traceId === rejected.data.trace.id && s.service === 'trogonai-llm-gateway'),
    'Exported gateway trace lost across restart',
  );
  check(inventory(0).GRANTS === preRestart.GRANTS, 'Restart issued access before a request');
  const resumed = (await plan(owner)).data;
  check(resumed.state === 'active', 'ChatGPT recovery lost the active state');
  check(resumed.connectionId === first.connectionId, 'ChatGPT recovery changed connection');
  check(
    resumed.models?.[0] === 'gpt-6',
    'ChatGPT recovery failed to discover the model (' + (resumed.modelError ?? 'empty') + ')',
  );
  const after = (await router(keyOwner)).data;
  check(
    after.state === 'active' && after.connectionId === key.connectionId && after.revision === key.revision,
    'OpenRouter recovery failed',
  );
  const reopened = await ledger(history, owner, account, 0);
  check(
    recovered.every((e, i) => JSON.stringify(e) === JSON.stringify(reopened.at(i - recovered.length))),
    'Expected identical history after restart',
  );
  const keyAccount = { ...work, connectionId: key.connectionId };
  const keyEvents = await ledger(keyHistory, keyOwner, keyAccount, 3);
  check(
    keyEvents.some((row) => row.operation === 'key'),
    'Expected key verification events',
  );
  const turn = { ...account, model: 'gpt-6', prompt: 'demo' };
  await call('/auth/chatgpt/test', other, turn, 409);
  const answer = await call('/auth/chatgpt/test', owner, turn);
  check(answer.data.text === 'ready' && answer.data.trace?.via === 'llm-gateway', 'Simulated gateway stream failed');
  const requests = [[answer.data.trace, 'completed', 'text']];
  for (const [prompt, expected, status, outcome] of [
    ['fixture-plan-limit', 'usage-limit', 200, 'usage_limit'],
    ['fixture-stream-limit', 'usage-limit', 200, 'usage_limit'],
    ['fixture-truncated', 'incomplete', 200, 'incomplete'],
    ['fixture-quota', 'quota', 429, 'quota'],
    ['fixture-unsupported', 'incomplete', 502, 'rejected'],
  ]) {
    const { data } = await call('/auth/chatgpt/test', owner, { ...turn, prompt }, status >= 400 ? status : 502);
    check(
      data.error === expected &&
        data.trace?.httpStatus === status &&
        (outcome === 'rejected' || data.trace?.via === 'llm-gateway') &&
        data.trace?.error === expected &&
        (outcome !== 'rejected' || data.trace.reason === 'relay') &&
        !JSON.stringify(data).includes('private provider detail') &&
        !JSON.stringify(data).includes('private partial'),
      'Simulated ' + prompt + ' was misclassified as ' + data.error + ' HTTP ' + data.trace?.httpStatus,
    );
    requests.push([data.trace, outcome]);
  }
  const generic = await call(
    '/auth/chatgpt/test',
    owner,
    { ...turn, prompt: 'fixture-generic-stream' },
    200,
    'text/event-stream',
  );
  check(generic.data.text === 'ready', 'Simulated generic stream did not complete');
  const tool = await call('/auth/chatgpt/test', owner, { ...turn, prompt: 'fixture-tool' });
  check(
    tool.data.text === null &&
      tool.data.trace?.via === 'llm-gateway' &&
      tool.data.trace?.httpStatus === 200 &&
      !tool.data.error &&
      !JSON.stringify(tool.data).includes('private provider detail'),
    'Simulated tool output was lost or disclosed',
  );
  console.log('Verified HTTP 200 plan limit, HTTP 429 quota, rejected response and generic stream.');
  console.log('Verified streaming and non-text output via the LLM Gateway after restart. Another browser was denied.');
  requests.push([generic.data.trace, 'completed', 'text'], [tool.data.trace, 'completed', 'non_text']);
  const rows = await ledger(history, owner, account, 0, {}, async (cursor) => {
    await call(history, owner, { ...account, cursor: 'x' + cursor }, 400);
    await call(keyHistory, keyOwner, { ...keyAccount, cursor }, 400);
    // New appends cannot shift or enlarge an in-progress read.
    await call('/auth/chatgpt/models', owner, account);
  });
  const refreshed = await ledger(history, owner, account, 0);
  await verifyConsole(run, requests, rows);
  console.log('Verified Console, authentication, grants, broker, relay ledger and stream outcomes on the same trace.');
  check(refreshed.length > rows.length, 'Expected new model check events after refresh');
  check(
    rows.some((row) => row.httpStatus === 429) &&
      rows.some((row) => row.operation === 'responses') &&
      rows.filter(
        (row) => row.source === 'GRANTS' && row.operation === 'responses' && Number(row.position) > preRestart.GRANTS,
      ).length === 2 &&
      !rows.some((row) => row.event === 'ConnectionGrantRenewed') &&
      rows.some((row) => row.event === 'CredentialRefreshCommitted'),
    'Expected quota, shared prompt access and credential refresh without a grant renewal',
  );
  if (env.PROVIDER_DEMO_VERIFY_IDLE === '1') {
    const baseline = inventory(0);
    console.log('Checking idle access across a full five-minute grant lifetime.');
    await new Promise((resolve) => setTimeout(resolve, 301000));
    const idle = inventory(0);
    check(
      Object.entries(baseline).every(([stream, position]) => idle[stream] === position),
      'Idle account wrote events',
    );
    const replies = [await call('/auth/chatgpt/test', owner, turn), await call('/auth/chatgpt/test', owner, turn)];
    check(
      replies.every((r) => r.data.text === 'ready'),
      'First requests after expiry failed',
    );
    const afterIdle = await ledger(history, owner, account, 0);
    const changes = afterIdle.filter((row) => row.source === 'GRANTS' && Number(row.position) > baseline.GRANTS);
    check(
      changes.length === 2 &&
        changes.every((row) => row.operation === 'responses') &&
        changes[0].event === 'ConnectionGrantActivated' &&
        changes[1].event === 'ConnectionGrantPrepared' &&
        changes[0].correlation !==
          rows.find((row) => row.event === 'ConnectionGrantActivated' && row.operation === 'responses')?.correlation,
      'Successive prompts must share one fresh grant and leave model-list access expired',
    );
    console.log('Idle history stayed unchanged. Successive prompts shared a fresh grant after expiry.');
  }
  const claim = rows.find((row) => row.event === 'InvocationClaimed' && row.operation === 'responses');
  const acquired = rows.find((row) => row.acquisition && row.correlation === claim?.correlation);
  check(
    claim?.correlation &&
      claim.relay &&
      acquired?.acquisition &&
      rows.some((row) => row.event === 'InvocationTerminal' && row.relay === claim.relay) &&
      rows.some((row) => row.event === 'CustodySucceeded' && row.acquisition === acquired.acquisition),
    'Expected a single invocation to join the relay and custody histories',
  );
  console.log('Verified all', rows.length, 'ChatGPT ledger events against JetStream, including failures and refresh.');
  const unlocked = await unlockSavedAccount(owner, history, account, turn);
  await call(
    '/auth/provider/disconnect',
    keyOwner,
    { ...work, connectionId: key.connectionId, revision: key.revision },
    204,
  );
  await call('/auth/chatgpt/disconnect', unlocked, account, 204);
  worker('worker-a', 403, 'responses');
  worker('worker-b', 403, 'models');
  await call(history, unlocked, account, 409);
  const closed = inventory(3);
  restart();
  worker('worker-a', 403, 'responses');
  check((await plan(unlocked)).data.intent === 'reconnect', 'Lost saved registration or resurrected connection');
  check((await router(keyOwner)).data.state === 'available', 'OpenRouter disconnect was lost');
  const nextOwner = (await router()).binding;
  const fresh = await connectRouter(nextOwner);
  check(fresh.connectionId !== key.connectionId && fresh.revision !== key.revision, 'Reused stale connection');
  const replacement = { ...work, connectionId: fresh.connectionId };
  await ledger(keyHistory, nextOwner, replacement, 3, closed);
  await call(keyHistory, nextOwner, keyAccount, 409);
  restart();
  await ledger(keyHistory, nextOwner, replacement, 3, closed);
  await call(
    '/auth/provider/disconnect',
    nextOwner,
    { ...work, connectionId: fresh.connectionId, revision: fresh.revision },
    204,
  );
  console.log('Disconnect persisted. New enrollment uses a new connection and revision.');
}
exercise().catch((error) => {
  console.error(
    'Provider demo check failed at',
    error.stack
      ?.split('\n')
      .find((line) => line.includes('verify.mjs:'))
      ?.trim(),
  );
  if (
    /^(Unexpected HTTP|Expected |ChatGPT |OpenRouter |Simulated |Missing browser|Wrong |Reused |Lost saved)/.test(
      error.message,
    )
  )
    console.error(error.message);
  process.exitCode = 1;
});
