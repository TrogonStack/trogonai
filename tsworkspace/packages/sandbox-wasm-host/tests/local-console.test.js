import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { EventEmitter, once } from 'node:events';
import { copyFile, mkdir, mkdtemp, open, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { PassThrough } from 'node:stream';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';
import { gzipSync } from 'node:zlib';

import { openImage } from '../console/local-image.js';
import { OwnedBrowserProcess } from './owned-browser-process.js';
import { syntheticHaltImage } from './synthetic-halt-image.js';

test('selected image core takes precedence over the bundled browser core', async (t) => {
  function imageFile(name, text) {
    const blob = new Blob([text]);
    Object.defineProperty(blob, 'webkitRelativePath', { value: 'image/' + name });
    return blob;
  }
  const disk = imageFile(
    'disk.json',
    JSON.stringify({
      version: 1,
      totalBytes: 4096,
      chunkSize: 4096,
      compression: 'raw',
      presentChunks: [],
      chunkPathTemplate: 'chunks/{idx}.bin',
    }),
  );
  const selected = imageFile('runtime.wasm', 'operator-core');
  const requests = [];
  t.mock.method(globalThis, 'fetch', async (url) => {
    requests.push(url.pathname);
    return new Response('release-core');
  });
  assert.equal((await openImage([disk, selected])).assets.module, selected);
  assert.deepEqual(requests, []);
  assert.equal(await (await openImage([disk])).assets.module.text(), 'release-core');
  assert.equal(requests.length, 1);
  assert.ok(requests[0].endsWith('/trogon-sandbox-arm64-core.wasm'));
  await assert.rejects(openImage([disk, imageFile('runtime.wasm', '')]), /Missing image file/);
  assert.equal(requests.length, 1);
});

async function checkpointDiskDigest(input) {
  const header = Buffer.alloc(72);
  const checkpoint = await open(input, 'r');
  try {
    assert.equal((await checkpoint.read(header)).bytesRead, header.length);
    assert.equal(header.toString('ascii', 0, 8), 'TRGVM001');
  } finally {
    await checkpoint.close();
  }
  return header.subarray(40, 72).toString('hex');
}

async function resumeInTerminal(binary, imageDirectory, input, output) {
  const invocation = promisify(execFile)(binary, [
    '--module',
    join(imageDirectory, 'runtime.wasm'),
    '--disk',
    join(imageDirectory, 'disk.json'),
    '--disk-sha256',
    await checkpointDiskDigest(input),
    '--save',
    output,
    '--expect',
    'native-resumed',
    '--timeout-seconds',
    '180',
    'restore',
    input,
  ]);
  invocation.child.stdin.end(
    'test "$(cat /tmp/console-file)" = console-saved && printf \'%s-%s\\n\' native resumed >/tmp/console-file && sync && cat /tmp/console-file\r',
  );
  await invocation;
}

function browserPipe(child) {
  const pending = new Map();
  const [input, output] = child.stdio.slice(3, 5);
  let failure,
    id = 0,
    buffer = '';
  const fail = (error) => {
    failure ??= error;
    for (const request of pending.values()) request.reject(failure);
    pending.clear();
  };
  const closed = () => fail(new Error('Browser closed before the console receipt'));
  output.setEncoding('utf8');
  output.on('data', (chunk) => {
    if (failure) return;
    buffer += chunk;
    for (let end; (end = buffer.indexOf('\0')) >= 0;) {
      let reply;
      try {
        reply = JSON.parse(buffer.slice(0, end));
        if (reply === null || typeof reply !== 'object' || Array.isArray(reply))
          throw new Error('Expected a debugging response object');
      } catch (cause) {
        fail(new Error('Invalid Chromium debugging response', { cause }));
        return;
      }
      buffer = buffer.slice(end + 1);
      const request = pending.get(reply.id);
      if (!request) continue;
      pending.delete(reply.id);
      if (reply.error) request.reject(new Error(reply.error.message));
      else request.resolve(reply.result);
    }
  });
  child.once('browser-exit', closed);
  child.once('exit', closed);
  child.once('error', fail);
  output.once('end', closed);
  output.once('error', fail);
  input.once('error', fail);
  return (method, params, sessionId) => {
    if (failure) return Promise.reject(failure);
    const reply = Promise.withResolvers();
    const requestId = ++id;
    pending.set(requestId, reply);
    const timer = setTimeout(() => {
      if (pending.delete(requestId)) reply.reject(new Error('Timed out waiting for Chromium ' + method));
    }, 10_000);
    input.write(JSON.stringify({ id: requestId, method, params, sessionId }) + '\0');
    return reply.promise.finally(() => clearTimeout(timer));
  };
}

async function until(read, label, timeout = 120_000) {
  if (process.env.SANDBOX_BROWSER_TEST_PROGRESS) process.stdout.write('Waiting for ' + label + '\n');
  const deadline = Date.now() + timeout;
  do {
    const value = await read();
    if (value) return value;
    await delay(200);
  } while (Date.now() < deadline);
  throw new Error('Timed out waiting for ' + label);
}

test('malformed debugging frames reject pending and future console requests', async () => {
  const child = new EventEmitter();
  const input = new PassThrough();
  const output = new PassThrough();
  child.stdio = [null, null, null, input, output];
  const call = browserPipe(child);
  const request = call('Browser.getVersion');
  const result = request.catch((error) => error);
  try {
    assert.doesNotThrow(() => output.write('not-json\0'));
    await assert.rejects(request, /Invalid Chromium debugging response/);
    await assert.rejects(call('Browser.getVersion'), /Invalid Chromium debugging response/);
  } finally {
    child.emit('exit');
    input.destroy();
    output.destroy();
    await result;
  }
});

const chrome = process.env.SANDBOX_CHROME,
  image = process.env.SANDBOX_WASM_FIXTURES;
async function withConsole(t, exercise) {
  const dir = await mkdtemp(join(tmpdir(), 'local-guest-ui-'));
  let owned;
  t.after(async () => {
    try {
      await owned?.stop();
    } catch (error) {
      t.diagnostic('Browser cleanup failed: ' + error.message);
      throw error;
    } finally {
      await rm(dir, { recursive: true, force: true, maxRetries: 3 });
    }
  });
  const staticPaths = new Set(['/console/', '/favicon.ico', '/trogon-sandbox-arm64-core.wasm']);
  for (const directory of ['src', 'console']) {
    for (const file of await readdir(new URL('../' + directory + '/', import.meta.url))) {
      staticPaths.add('/' + directory + '/' + file);
    }
  }
  let unexpectedRequests = 0;
  const server = createServer(async (req, res) => {
    if (
      req.method !== 'GET' ||
      !staticPaths.has(req.url) ||
      Number(req.headers['content-length'] ?? 0) !== 0 ||
      req.headers['transfer-encoding']
    ) {
      unexpectedRequests++;
    }
    const path = req.url === '/console/' ? '/console/index.html' : req.url;
    if (path === '/trogon-sandbox-arm64-core.wasm' && core) {
      try {
        res.writeHead(200, { 'Content-Type': 'application/wasm' }).end(await readFile(core));
      } catch {
        res.destroy();
      }
      return;
    }
    if (!/^\/(console|src)\/[a-z-]+\.(html|css|js)$/.test(path)) return res.writeHead(404).end();
    const type = path.endsWith('.js') ? 'text/javascript' : path.endsWith('.css') ? 'text/css' : 'text/html';
    try {
      res.writeHead(200, { 'Content-Type': type }).end(await readFile(new URL('..' + path, import.meta.url)));
    } catch {
      res.destroy();
    }
  });
  server.on('upgrade', (_request, socket) => {
    unexpectedRequests++;
    socket.destroy();
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  owned = new OwnedBrowserProcess(
    chrome,
    [
      '--headless=new',
      '--no-first-run',
      '--disable-background-networking',
      '--remote-debugging-pipe',
      '--user-data-dir=' + join(dir, 'profile'),
      'about:blank',
    ],
    { persistentGroupLeader: true, debuggingPipe: true },
  );
  const call = browserPipe(owned.child);
  await call('Browser.setDownloadBehavior', { behavior: 'allow', downloadPath: dir });
  const { targetId } = await call('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await call('Target.attachToTarget', { targetId, flatten: true });
  const page = (method, params = {}) => call(method, params, sessionId);
  const value = async (expression) => {
    const reply = await page('Runtime.evaluate', {
      expression,
      returnByValue: true,
      userGesture: true,
      awaitPromise: true,
    });
    if (reply.exceptionDetails) throw new Error(reply.exceptionDetails.text);
    return reply.result.value;
  };
  async function choose(selector, path) {
    const { root } = await page('DOM.getDocument');
    const { nodeId } = await page('DOM.querySelector', { nodeId: root.nodeId, selector });
    await page('DOM.setFileInputFiles', { nodeId, files: [path] });
    const selected = JSON.stringify(basename(path));
    await until(
      () =>
        value(`(() => {
        const picker = document.querySelector(${JSON.stringify(selector)});
        const file = picker.files[0];
        return picker.webkitdirectory ? file?.webkitRelativePath.split('/')[0] === ${selected} : file?.name === ${selected};
      })()`),
      'file picker selection',
      10000,
    );
  }
  async function start(source) {
    await value(
      'source.value=' + JSON.stringify(source) + ';source.dispatchEvent(new Event("change"));setup.requestSubmit()',
    );
    await until(async () => {
      const feedback = await value('document.querySelector("#feedback").textContent');
      if (feedback) throw new Error(feedback);
      return value('document.querySelector("#status").textContent==="Running"');
    }, 'machine startup');
  }
  async function command(line, receipt) {
    const offset = await value('transcript.textContent.length');
    await value('input.value=' + JSON.stringify(line) + ';command.requestSubmit()');
    await until(
      () => value('transcript.textContent.slice(' + offset + ').includes(' + JSON.stringify(receipt) + ')'),
      'guest command receipt',
    );
  }
  await page('Page.navigate', { url: 'http://127.0.0.1:' + server.address().port + '/console/' });
  await until(
    () => value('document.readyState==="complete" && !!document.querySelector("#directory")'),
    'image picker',
  );
  await exercise({ dir, value, choose, start, command, unexpectedRequests: () => unexpectedRequests });
}

test(
  'local console boots a selected image and reopens a downloaded guest checkpoint',
  {
    skip: !(chrome && image) && 'requires Chromium and a local operator image directory',
    timeout: 480_000,
  },
  async (t) => {
    await withConsole(t, async ({ dir, value, choose, start, command }) => {
      await choose('#directory', image);
      await until(() => value('directory.files.length > 0'), 'image selection');
      await start('warm');
      await command("printf 'console-%s\\n' saved >/tmp/console-file; cat /tmp/console-file", '\nconsole-saved\n');
      await value('save.click()');
      const filename = await until(
        async () => (await readdir(dir)).find((file) => file.endsWith('.trgvm')),
        'completed checkpoint download',
      );
      await value('window.confirm=()=>true;document.querySelector("#stop").click()');
      await until(() => value('!configuration.disabled'), 'worker shutdown');
      let restore = join(dir, filename);
      let receipt = '\nconsole-saved\n';
      if (process.env.SANDBOX_CONSOLE_NATIVE) {
        const returned = join(dir, 'from-terminal.trgvm');
        await resumeInTerminal(process.env.SANDBOX_CONSOLE_NATIVE, image, restore, returned);
        restore = returned;
        receipt = '\nnative-resumed\n';
      }
      await choose('#checkpoint', restore);
      await start('checkpoint');
      await command('cat /tmp/console-file', receipt);
      assert.equal(await value('document.querySelector("#interrupt").disabled'), false);
    });
  },
);

const firmware = process.env.SANDBOX_ARM64_FIRMWARE;
const core = process.env.SANDBOX_ARM64_CORE;

test(
  'local console can fork, switch and stop independent machines',
  {
    skip: !(chrome && core && firmware) && 'requires Chromium, first-party core and console firmware',
    timeout: 180_000,
  },
  async (t) => {
    await withConsole(t, async ({ dir, value, choose, start, command, unexpectedRequests }) => {
      const fixture = join(dir, 'firmware');
      await mkdir(join(fixture, 'chunks'), { recursive: true });
      await Promise.all([
        copyFile(firmware, join(fixture, 'kernel')),
        writeFile(join(fixture, 'initrd.cpio.gz'), gzipSync(Buffer.alloc(1))),
        writeFile(join(fixture, 'chunks/0.bin'), Buffer.alloc(4096, 68)),
        writeFile(
          join(fixture, 'disk.json'),
          JSON.stringify({
            version: 1,
            totalBytes: 8192,
            chunkSize: 4096,
            compression: 'raw',
            presentChunks: [0],
            chunkPathTemplate: 'chunks/{idx}.bin',
          }),
        ),
      ]);
      await choose('#directory', fixture);
      await value('memory.value=2');
      await start('cold');
      await until(() => value("transcript.textContent.includes('A64 ready')"), 'firmware boot');
      assert.equal(await value("!!document.querySelector('#fork:enabled')"), true, 'fork control is available');
      await value("document.querySelector('#fork').click()");
      await until(() => value("document.querySelector('#machines').options.length===2 && !input.disabled"), 'fork');
      await command('copy', 'COPY');
      await value("input.value='unfinished copy command'");
      await value('save.click()');
      const checkpoint = await until(
        async () => (await readdir(dir)).find((name) => name.endsWith('.trgvm')),
        'fork checkpoint download',
      );
      await value(
        "const picker=document.querySelector('#machines');picker.selectedIndex=0;picker.dispatchEvent(new Event('change'))",
      );
      assert.equal(await value("transcript.textContent.includes('COPY')"), false);
      assert.equal(await value('input.value'), '');
      await command('original', 'ORIGINAL');
      await value("picker.selectedIndex=1;picker.dispatchEvent(new Event('change'))");
      assert.equal(await value('input.value'), 'unfinished copy command');
      assert.equal(
        await value("transcript.textContent.includes('COPY') && !transcript.textContent.includes('ORIGINAL')"),
        true,
      );
      await value("window.confirm=()=>true;document.querySelector('#stop').click()");
      await until(() => value('picker.options.length===1 && !input.disabled'), 'original machine');
      await command('alive', 'ALIVE');
      await value("document.querySelector('#stop').click()");
      await until(() => value('!configuration.disabled'), 'last machine stopped');
      await choose('#checkpoint', join(dir, checkpoint));
      await start('checkpoint');
      await command('restored', 'RESTORED');
      await value("document.querySelector('#stop').click()");
      await until(() => value('!configuration.disabled'), 'restored machine stopped');
      assert.equal(unexpectedRequests(), 0, 'the console origin received only static asset reads');
    });
  },
);

test(
  'standalone console displays the faulting PC and opcode from a cold guest',
  { skip: !(chrome && core) && 'requires Chromium and the compiled first-party core', timeout: 30000 },
  async (t) => {
    await withConsole(t, async ({ dir, value, choose, unexpectedRequests }) => {
      const fixture = join(dir, 'halt');
      const supplied = process.env.SANDBOX_CONSOLE_HALT_FIXTURE;
      const kernel = Buffer.from(syntheticHaltImage(0x80000n, 72));
      await mkdir(join(fixture, 'chunks'), { recursive: true });
      if (supplied) {
        assert.deepEqual(await readFile(join(supplied, 'kernel')), kernel);
        for (const name of ['kernel', 'initrd.cpio.gz', 'disk.json', 'chunks/0.bin']) {
          await copyFile(join(supplied, name), join(fixture, name));
        }
      } else {
        await writeFile(join(fixture, 'kernel'), kernel);
        await writeFile(join(fixture, 'initrd.cpio.gz'), gzipSync(Buffer.alloc(1)));
        await writeFile(
          join(fixture, 'disk.json'),
          JSON.stringify({
            version: 1,
            totalBytes: 8192,
            chunkSize: 4096,
            compression: 'raw',
            presentChunks: [],
            chunkPathTemplate: 'chunks/{idx}.bin',
          }),
        );
      }
      await choose('#directory', fixture);
      await until(() => value('directory.files.length > 0'), 'synthetic image selection');
      await value(
        'source.value="cold"; source.dispatchEvent(new Event("change")); memory.value=2; setup.requestSubmit()',
      );
      const feedback = await until(
        () => value('document.querySelector("#feedback").innerText'),
        'guest halt diagnostic',
      );
      assert.equal(feedback, 'Guest halted (2) at PC 0x4008004c after 4 instructions (opcode 0xffffffff).');
      assert.equal(await value('transcript.innerText'), 'H');
      assert.equal(await value('document.querySelector("#status").innerText'), 'Stopped');
      assert.equal(await value('!configuration.disabled && input.disabled'), true);
      assert.equal(unexpectedRequests(), 0);
      t.diagnostic(feedback);
    });
  },
);

async function syntheticConsoleImage(dir, kernel) {
  const fixture = join(dir, 'image');
  await mkdir(fixture);
  await Promise.all([
    copyFile(kernel, join(fixture, 'kernel')),
    writeFile(join(fixture, 'initrd.cpio.gz'), gzipSync(Buffer.alloc(1))),
    writeFile(
      join(fixture, 'disk.json'),
      JSON.stringify({
        version: 1,
        totalBytes: 8192,
        chunkSize: 4096,
        compression: 'raw',
        presentChunks: [],
        chunkPathTemplate: 'chunks/{idx}.bin',
      }),
    ),
  ]);
  return fixture;
}

async function consoleReceipt(value, expected) {
  let feedback, output;
  try {
    await until(
      async () => {
        ({ feedback, output } = await value(
          '({feedback: document.querySelector("#feedback").textContent, output: transcript.textContent})',
        ));
        return output.includes(expected);
      },
      expected,
      10000,
    );
  } catch (cause) {
    throw new Error('Expected ' + expected + ', got ' + JSON.stringify({ feedback, output }), { cause });
  }
}

async function stopSelectedMachine(value) {
  await value('window.confirm=()=>true; document.querySelector("#stop").click()');
  await until(() => value('!configuration.disabled'), 'machine shutdown');
}

const httpGuest = process.env.SANDBOX_ARM64_NETWORK_FIRMWARE;
const tiledGuest = process.env.SANDBOX_ARM64_GPU_TILED_MATRIX_FIRMWARE;

test(
  'standalone console serves only the selected package mirror to the PCI HTTP guest',
  {
    skip: !(chrome && core && httpGuest) && 'requires Chromium, the first-party core and synthetic HTTP firmware',
    timeout: 60000,
  },
  async (t) => {
    await withConsole(t, async ({ dir, value, choose, start, unexpectedRequests }) => {
      const fixture = await syntheticConsoleImage(dir, httpGuest);
      const packages = join(dir, 'packages');
      const other = join(dir, 'other-packages');
      await mkdir(packages);
      await mkdir(other);
      await writeFile(join(packages, 'fixture'), 'net-proof-ok');
      await writeFile(join(other, 'different'), 'net-proof-ok');
      await choose('#directory', fixture);
      await value('memory.value=2; document.querySelector("#package-mirror summary").click()');
      await choose('#mirror-directory', packages);
      await until(() => value('!document.querySelector("#clear-mirror").hidden'), 'chosen mirror');
      await value('document.querySelector("#clear-mirror").click()');
      assert.equal(await value('document.querySelector("#mirror-directory").files.length'), 0);
      await choose('#mirror-directory', packages);
      await start('cold');
      await consoleReceipt(value, 'HTTP guest received net-proof-ok');
      assert.equal(await value('document.querySelector("#mirror-directory").files.length'), 0);
      await stopSelectedMachine(value);

      await choose('#mirror-directory', other);
      await start('cold');
      await consoleReceipt(value, 'missing response');
      assert.equal(await value('transcript.textContent.includes("HTTP guest received net-proof-ok")'), false);
      assert.equal(unexpectedRequests(), 0);
      t.diagnostic('The PCI guest read /fixture from the chosen folder and failed to find it in the next folder.');
    });
  },
);

test(
  'standalone console Metal switch controls the tiled PCI GPU guest',
  {
    skip: !(chrome && core && tiledGuest) && 'requires Chromium, the first-party core and synthetic tiled GPU firmware',
    timeout: 60000,
  },
  async (t) => {
    await withConsole(t, async ({ dir, value, choose, start, command, unexpectedRequests }) => {
      const fixture = await syntheticConsoleImage(dir, tiledGuest);
      await choose('#directory', fixture);
      assert.equal(await value('metal.checked'), false);
      await value(
        'source.value="cold"; source.dispatchEvent(new Event("change")); memory.value=2; setup.requestSubmit()',
      );
      await consoleReceipt(value, '!');
      await stopSelectedMachine(value);
      const adapter = await value(
        '(async () => { const adapter = await navigator.gpu?.requestAdapter(); return adapter && { vendor: adapter.info.vendor, architecture: adapter.info.architecture, fallback: adapter.info.isFallbackAdapter }; })()',
      );
      assert.ok(adapter, 'a WebGPU adapter is required for the Metal test');
      assert.equal(adapter.fallback, false, 'a hardware WebGPU adapter is required');
      await value('metal.click()');
      await start('cold');
      await consoleReceipt(value, 'gpu active');
      await value('save.click()');
      await until(
        () => value('document.querySelector("#feedback").textContent.includes("Release guest GPU resources")'),
        'active GPU checkpoint refusal',
      );
      await command('g', 'gpu idle Z');
      const output = await value('transcript.textContent');
      assert.match(output, /gpu add_bias 16\ngpu multiply_matrices_tiled 4096\ngpu idle Z/);
      await value('save.click()');
      const checkpoint = await until(
        async () => (await readdir(dir)).find((name) => name.endsWith('.trgvm')),
        'idle GPU checkpoint',
      );
      assert.ok(checkpoint);
      if (process.env.SANDBOX_CONSOLE_NATIVE) {
        const saved = join(dir, checkpoint);
        const returned = join(dir, 'gpu-terminal.trgvm');
        const child = promisify(execFile)(process.env.SANDBOX_CONSOLE_NATIVE, [
          '--module',
          core,
          '--disk',
          join(fixture, 'disk.json'),
          '--disk-sha256',
          await checkpointDiskDigest(saved),
          '--metal',
          '--expect',
          'AA',
          '--save',
          returned,
          '--timeout-seconds',
          '30',
          'restore',
          saved,
        ]);
        child.child.stdin.end('a?');
        assert.match((await child).stdout, /AA/);
        await stopSelectedMachine(value);
        await choose('#checkpoint', returned);
        await start('checkpoint');
        await command('?b?', 'ABB');
        t.diagnostic('The terminal updated the idle GPU checkpoint and Chromium resumed its result.');
      }
      assert.equal(unexpectedRequests(), 0);
      t.diagnostic(
        'Hardware WebGPU ' + adapter.vendor + ' ' + adapter.architecture + ' verified 4,096 guest matrix values.',
      );
    });
  },
);
