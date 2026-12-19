import { BrowserMachine } from '../src/index.js';

async function stage(name, signal) {
  await fetch('/stage', { method: 'POST', body: name, signal });
}

function terminal() {
  const decoder = new TextDecoder();
  const session = { output: '' };
  session.onConsole = (bytes) => {
    session.output += decoder.decode(bytes, { stream: true });
  };
  return session;
}

async function command(machine, session, input, pattern, retry, signal) {
  const start = session.output.length,
    deadline = signal ? Infinity : performance.now() + 240000;
  let next = 0;
  while (performance.now() < deadline) {
    signal?.throwIfAborted();
    const match = session.output.slice(start).match(pattern);
    if (match) return match[0];
    if (performance.now() >= next) {
      machine.write('\r' + input + '\r');
      next = retry ? performance.now() + 4000 : Infinity;
    }
    await new Promise((done, reject) => {
      const timer = setTimeout(() => {
        signal?.removeEventListener('abort', cancel);
        done();
      }, 100);
      function cancel() {
        clearTimeout(timer);
        reject(signal.reason);
      }
      signal?.addEventListener('abort', cancel, { once: true });
      if (signal?.aborted) cancel();
    });
  }
  throw new Error('Guest receipt timed out for ' + input);
}

function watchColdMachine(machine, controller) {
  machine.closed.then((exit) => {
    if (exit.kind === 'closed') return;
    if (exit.kind === 'error') {
      controller.abort(exit.error);
      return;
    }
    const detail = ['Guest halted with reason ' + exit.reason];
    if (exit.programCounter !== undefined) detail.push('PC 0x' + exit.programCounter.toString(16));
    if (exit.instructions !== undefined) detail.push(exit.instructions + ' instructions');
    if (exit.instruction !== undefined) detail.push('opcode 0x' + exit.instruction.toString(16).padStart(8, '0'));
    controller.abort(new Error(detail.join(', ')));
  });
}

const warmFile = {
  path: '/tmp/portable-state',
  content: 'Goodbye, World!',
  checksum: /2747902096\s+16\s+\/tmp\/portable-state/,
};
const coldFile = {
  path: '/tmp/first-party-browser-state',
  content: 'first-party-browser',
  checksum: /4134529375\s+20\s+\/tmp\/first-party-browser-state/,
};

async function exchangeFile(assets, machine, session, file, signal, controller) {
  await stage('portable checkpoint', signal);
  await command(
    machine,
    session,
    `printf '${file.content}\\n' >${file.path} && sync && cksum ${file.path}`,
    file.checksum,
    false,
    signal,
  );
  const response = await fetch('/exchange', { method: 'POST', body: await machine.checkpoint(), signal });
  if (!response.ok) throw new Error('Darwin checkpoint exchange failed');
  const resumed = terminal();
  const returned = await BrowserMachine.open(
    assets,
    { kind: 'checkpoint', state: await response.blob() },
    { onConsole: resumed.onConsole, signal },
  );
  try {
    if (controller) watchColdMachine(returned, controller);
    await command(
      returned,
      resumed,
      `while IFS= read -r line || [ -n "$line" ]; do printf '%s\\n' "$line"; done <${file.path}`,
      /[\r\n]managed-update[\r\n]/,
      true,
      signal,
    );
    return (await command(machine, session, 'cksum ' + file.path, file.checksum, false, signal)).replace(/\s+/g, ' ');
  } finally {
    returned.close();
  }
}

async function cloneSample(machine, session, signal, parent = false) {
  const row = await command(
    machine,
    session,
    parent
      ? 'trg_ram=parent; /usr/bin/clone-probe'
      : '[ "$trg_ram" = parent ] && { trg_ram=child; /usr/bin/clone-probe; }',
    /[\r\n]clone-probe \d+ \d+ [a-f0-9]{32}[\r\n]/,
    false,
    signal,
  );
  const [, seconds, ticks, digest] = row.trim().split(' ');
  return { seconds: Number(seconds), ticks: BigInt(ticks), digest };
}

async function verifyClones(assets, machine, session, signal, controller) {
  await stage('RAM clones', signal);
  const parent = await cloneSample(machine, session, signal, true);
  const seen = new Set([parent.digest]);
  const state = await machine.checkpoint();
  for (const useFork of [false, false, true]) {
    const terminalState = terminal();
    const options = { onConsole: terminalState.onConsole, signal };
    const lower = Math.floor(Date.now() / 1000);
    const child = useFork
      ? await machine.fork(options)
      : await BrowserMachine.open(assets, { kind: 'checkpoint', state }, options);
    try {
      watchColdMachine(child, controller);
      const sample = await cloneSample(child, terminalState, signal);
      if (sample.seconds < lower || sample.seconds > Math.floor(Date.now() / 1000) + 5)
        throw new Error('Clone calendar missed host UTC');
      if (sample.ticks <= parent.ticks || seen.has(sample.digest))
        throw new Error('Clone monotonic time or entropy check failed');
      seen.add(sample.digest);
    } finally {
      child.close();
    }
  }
  await command(machine, session, 'printf "%s%s\\n" ram- "$trg_ram"', /[\r\n]ram-parent[\r\n]/, false, signal);
}

export async function proveFirstPartyCold(assets, fixture) {
  const controller = new AbortController();
  const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(540000)]);
  const session = terminal();
  await stage('first-party cold boot', signal);
  const machine = await BrowserMachine.open(
    assets,
    {
      kind: 'cold',
      memoryMiB: 512,
      kernel: fixture.kernel,
      initrd: fixture.initrd,
      initrdGzip: true,
      arguments: 'serial=3 rd=disk0s2 -s -trgclone',
      entropy: 'darwin-xnu',
    },
    { onConsole: session.onConsole, signal },
  );
  try {
    watchColdMachine(machine, controller);
    const guest = (await command(machine, session, 'uname -s -m', /[\r\n]Darwin[ \t]+arm64[\r\n]/, true, signal))
      .trim()
      .replace(/\s+/g, ' ');
    await verifyClones(assets, machine, session, signal, controller);
    const original = await exchangeFile(assets, machine, session, coldFile, signal, controller);
    return {
      boot: 'cold',
      ramClones: 3,
      guest,
      moduleSha256: assets.module.sha256,
      original,
      portableFile: 'managed-update',
    };
  } finally {
    machine.close();
  }
}

async function prove() {
  const fixture = await (await fetch('/fixture')).json();
  const assets = { module: fixture.module, disk: { ...fixture.disk, chunks: new Map(fixture.disk.chunks) } };
  if (fixture.firstPartyCold) {
    globalThis.receipts.push(await proveFirstPartyCold(assets, fixture));
    return;
  }
  const snapshot = { kind: 'bootSnapshot', state: fixture.snapshot };
  for (const cached of [false, true]) {
    await stage(cached ? 'offline restore' : 'first restore');
    if (cached) {
      for (const asset of [assets.module, snapshot.state, ...assets.disk.chunks.values()]) asset.url = '/unavailable';
    }
    const session = terminal(),
      start = performance.now();
    const machine = await BrowserMachine.open(assets, snapshot, {
      onConsole: session.onConsole,
      network: { mirror: new Map([['/pkg', new Blob(['catalog-ok'])]]) },
    });
    try {
      await command(machine, session, 'uname -s -m', /Darwin\s+arm64/, true);
      const elapsedMs = Math.round(performance.now() - start);
      await command(machine, session, 'curl -fsS http://10.0.2.2:8080/pkg; echo', /[\r\n]catalog-ok[\r\n]/, true);
      globalThis.receipts.push({ cache: cached ? 'offline' : 'empty', elapsedMs });
      if (cached && fixture.exchange) {
        await exchangeFile(assets, machine, session, warmFile);
        globalThis.receipts.push({ portableFile: 'managed-update' });
      }
    } finally {
      machine.close();
    }
  }
  await stage('WebGPU discovery');
  if (!fixture.requireGpu && !(await navigator.gpu?.requestAdapter())) {
    globalThis.receipts.push({ metal: 'unavailable' });
    return;
  }
  const session = terminal();
  let busyCheck;
  async function onConsole(bytes) {
    session.onConsole(bytes);
    if (!busyCheck && session.output.includes('matmul 64x64: PASS')) {
      busyCheck = machine.checkpoint().then(
        () => false,
        (error) => /Release guest GPU resources/.test(error.message),
      );
      await busyCheck;
    }
  }
  const machine = await BrowserMachine.open(
    assets,
    {
      kind: 'cold',
      memoryMiB: 512,
      kernel: fixture.kernel,
      initrd: fixture.initrd,
      initrdGzip: true,
      arguments: 'serial=3 rd=disk0s2 -s -trgclone',
      entropy: 'darwin-xnu',
    },
    { metal: { sharedMemoryMiB: 64 }, onConsole },
  );
  try {
    await stage('cold guest serial');
    await command(machine, session, 'uname -s -m', /Darwin\s+arm64/, true);
    await stage('Metal computation');
    const result = await command(
      machine,
      session,
      '/usr/local/bin/metal-demo',
      /matmul 64x64: PASS \(max_err=0\.000000[^)]+\)/,
      false,
    );
    if (!(await busyCheck)) throw new Error('Active Metal resources were not refused at checkpoint');
    await command(machine, session, "printf '%s%s\\n' gpu idle", /[\r\n]gpuidle[\r\n]/, false);
    await stage('idle GPU checkpoint');
    const forkSession = terminal();
    const fork = await machine.fork({ onConsole: forkSession.onConsole });
    try {
      await command(fork, forkSession, 'uname -s -m', /Darwin\s+arm64/, true);
    } finally {
      fork.close();
    }
    globalThis.receipts.push({ metal: result, activeGpuCheckpoint: 'refused', idleGpuCheckpoint: 'restored' });
  } finally {
    machine.close();
  }
}

async function report(outcome) {
  await fetch('/result', { method: 'POST', body: JSON.stringify(outcome) });
}
if (typeof window !== 'undefined') {
  globalThis.receipts = [];
  prove().then(
    () => report({ ok: true, receipts: globalThis.receipts }),
    (error) => report({ ok: false, message: String(error.message).slice(0, 512) }),
  );
}
