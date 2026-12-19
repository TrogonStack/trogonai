import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';

import { nodeCommand } from './owned-browser-node-command.js';

const posix = { skip: process.platform === 'win32', timeout: 15000 };

function snapshot(pid) {
  try {
    const output = execFileSync('/bin/ps', ['-p', String(pid), '-o', 'pid=,pgid=,lstart='], {
      encoding: 'utf8',
      timeout: 500,
      stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...process.env, LC_ALL: 'C', COMMAND_MODE: 'unix2003' },
    }).trim();
    const match = /^(\d+)\s+(\d+)\s+(.+)$/.exec(output);
    if (!match) return undefined;
    return { pid: Number(match[1]), group: Number(match[2]), start: match[3].replace(/\s+/g, ' ') };
  } catch (error) {
    if (error.status === 1) return undefined;
    throw error;
  }
}

function sameBirth(recorded, current) {
  return (
    !!current && current.pid === recorded.pid && current.group === recorded.group && current.start === recorded.start
  );
}

function killExact(recorded) {
  const current = snapshot(recorded.pid);
  if (!sameBirth(recorded, current)) return;
  try {
    process.kill(recorded.pid, 'SIGKILL');
  } catch (error) {
    if (error.code !== 'ESRCH') throw error;
  }
}

async function waitReady(path, deadlineMs) {
  const deadline = performance.now() + deadlineMs;
  while (true) {
    try {
      return JSON.parse(await readFile(path, 'utf8'));
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
    assert.ok(performance.now() < deadline, 'synthetic abort fixture readiness deadline');
    await delay(10);
  }
}

async function waitGone(recorded, deadlineMs) {
  const deadline = performance.now() + deadlineMs;
  while (true) {
    if (!sameBirth(recorded, snapshot(recorded.pid))) return true;
    if (performance.now() >= deadline) return false;
    await delay(10);
  }
}

for (const resistant of [false, true]) {
  const mode = resistant ? 'escalates to SIGKILL' : 'finishes after SIGTERM';
  test('browser group cleanup after owner SIGKILL ' + mode, posix, async (t) => {
    const abortBoundMs = resistant ? 8000 : 3500;
    const directory = await mkdtemp(join(tmpdir(), 'owned-browser-abort-'));
    const identities = [];
    let owner;
    t.after(async () => {
      for (const recorded of identities) killExact(recorded);
      if (owner && owner.exitCode === null && owner.signalCode === null) {
        try {
          owner.kill('SIGKILL');
        } catch (error) {
          if (error.code !== 'ESRCH') throw error;
        }
      }
      await rm(directory, { recursive: true, force: true });
    });

    const browserSource = [
      "import { spawn } from 'node:child_process';",
      "import { writeFileSync } from 'node:fs';",
      resistant ? 'process.on("SIGTERM", () => {});' : '',
      'const descendant = spawn(process.execPath, ["-e", ' +
        JSON.stringify((resistant ? 'process.on("SIGTERM", () => {});' : '') + 'setInterval(() => {}, 1000)') +
        '], { stdio: "ignore" });',
      'writeFileSync(process.argv[1], JSON.stringify({ browser: process.pid, descendant: descendant.pid }), { flag: "wx" });',
      'setInterval(() => {}, 1000);',
    ].join('\n');
    const ownerSource = [
      "import { readFileSync, writeFileSync } from 'node:fs';",
      'import { OwnedBrowserProcess } from ' +
        JSON.stringify(new URL('./owned-browser-process.js', import.meta.url).href) +
        ';',
      'import { nodeCommand } from ' +
        JSON.stringify(new URL('./owned-browser-node-command.js', import.meta.url).href) +
        ';',
      'const directory = process.argv[2];',
      'const browser = nodeCommand(["--input-type=module", "-e", ' +
        JSON.stringify(browserSource) +
        ', directory + "/browser.json"]);',
      'const owned = new OwnedBrowserProcess(browser.executable, browser.args, { persistentGroupLeader: true });',
      'const deadline = Date.now() + 3000;',
      'function publish() {',
      '  try {',
      '    const spawned = JSON.parse(readFileSync(directory + "/browser.json", "utf8"));',
      '    writeFileSync(directory + "/ready.json", JSON.stringify({',
      '      owner: process.pid,',
      '      leader: owned.child.pid,',
      '      browser: spawned.browser,',
      '      descendant: spawned.descendant,',
      '      connected: owned.child.connected,',
      '    }), { flag: "wx" });',
      '  } catch (error) {',
      '    if (Date.now() > deadline) {',
      '      writeFileSync(directory + "/ready-error.txt", String(error && error.stack || error));',
      '      process.exit(2);',
      '    }',
      '    setTimeout(publish, 10);',
      '  }',
      '}',
      'publish();',
      'setInterval(() => {}, 1000);',
    ].join('\n');
    const ownerPath = join(directory, 'owner.mjs');
    await writeFile(ownerPath, ownerSource);
    const command = nodeCommand([ownerPath, directory]);
    owner = spawn(command.executable, command.args, { stdio: ['ignore', 'ignore', 'pipe'] });
    const ready = await Promise.race([
      waitReady(join(directory, 'ready.json'), 4000),
      new Promise((_, reject) => {
        owner.once('exit', (code, signal) =>
          reject(new Error('synthetic owner exited before ready: ' + code + '/' + signal)),
        );
      }),
    ]);
    assert.equal(ready.connected, true);
    const observer = snapshot(process.pid);
    assert.ok(observer);
    for (const name of ['owner', 'leader', 'browser', 'descendant']) {
      const current = snapshot(ready[name]);
      assert.ok(current, name + ' must be live before the owner is killed');
      identities.push(current);
    }
    const leader = identities[1];
    assert.equal(leader.group, ready.leader);
    assert.equal(identities[2].group, ready.leader);
    assert.equal(identities[3].group, ready.leader);

    process.kill(ready.owner, 'SIGKILL');
    const ownerDeadline = performance.now() + 2000;
    while (owner.exitCode === null && owner.signalCode === null) {
      assert.ok(performance.now() < ownerDeadline, 'synthetic owner SIGKILL deadline');
      await delay(10);
    }
    assert.equal(owner.signalCode, 'SIGKILL');
    assert.ok(sameBirth(observer, snapshot(process.pid)), 'observer must survive the synthetic owner SIGKILL');

    const gone = await Promise.all([
      waitGone(identities[1], abortBoundMs),
      waitGone(identities[2], abortBoundMs),
      waitGone(identities[3], abortBoundMs),
    ]);
    assert.deepEqual(gone, [true, true, true], 'owned leader, browser and descendant must disappear after IPC loss');
    assert.ok(sameBirth(observer, snapshot(process.pid)));
    try {
      process.kill(-ready.leader, 0);
      assert.fail('owned process group must be absent after abort cleanup');
    } catch (error) {
      assert.equal(error.code, 'ESRCH');
    }
  });
}
