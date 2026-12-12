import { BrowserMachine } from '../src/index.js';

async function open(assets, boot, network) {
  let output = '';
  let wake;
  const machine = await BrowserMachine.open(assets, boot, {
    network,
    onConsole(bytes) {
      output += new TextDecoder().decode(bytes);
      wake?.();
    },
  });
  return {
    machine,
    async expect(value) {
      while (output.length < value.length)
        await new Promise((resolve) => {
          wake = resolve;
        });
      if (output !== value) throw new Error('Unexpected guest console output');
      output = '';
    },
  };
}

async function prove() {
  const [core, firmware] = await Promise.all(['/core', '/firmware'].map(async (p) => (await fetch(p)).blob()));
  if (location.search === '?metal' || location.search === '?metal-tiled') {
    const { checkMetalTranslation } = await import('./metal-translation.js');
    return checkMetalTranslation(await core.arrayBuffer(), new Uint8Array(await firmware.arrayBuffer()), {
      tiled: location.search === '?metal-tiled',
    });
  }
  const assets = {
    module: core,
    disk: {
      size: 8192,
      chunkBytes: 4096,
      compression: 'raw',
      chunks: new Map([[0, new Blob([new Uint8Array(4096).fill(68)])]]),
    },
  };
  const boot = {
    kind: 'cold',
    memoryMiB: 2,
    kernel: firmware,
    initrd: new Blob([new Uint8Array(1)]),
    arguments: '',
    initrdGzip: false,
  };
  if (location.search === '?network-relay') {
    const address = 'DHCP ACK 10.0.2.15 gateway 10.0.2.2 DNS 10.0.2.3\nDNS fixture.test 198.18.0.1\n';
    for (const [scenario, host, port, receipt] of [
      ['allowed', 'fixture.test', 8080, 'HTTP guest received net-proof-ok\n'],
      ['address', '198.18.0.1', 8080, 'relay refused\n'],
      ['port', 'fixture.test', 8081, 'relay refused\n'],
    ]) {
      const network = {
        relay: { url: 'ws://' + location.host + '/relay/' + scenario, destinations: [{ host, port }] },
      };
      const session = await open(assets, boot, network);
      try {
        await session.expect(address + receipt);
      } finally {
        session.machine.close();
      }
    }
    return;
  }
  if (location.search === '?network') {
    const mirror = new Map([['/fixture', new Blob(['net-proof-ok'])]]);
    for (const [network, receipt] of [
      [{ mirror }, 'HTTP guest received net-proof-ok\n'],
      [{}, 'relay refused\n'],
    ]) {
      const session = await open(assets, boot, network);
      try {
        await session.expect(receipt);
      } finally {
        session.machine.close();
      }
    }
    return;
  }
  const first = await open(assets, boot);
  try {
    await first.expect('A64 ready\nD');
    const checkpoint = await first.machine.checkpoint();
    if (location.search === '?exchange') {
      const reply = await fetch('/exchange', { method: 'POST', body: checkpoint });
      if (!reply.ok) throw new Error('Managed checkpoint exchange failed');
      const returned = await open(assets, { kind: 'checkpoint', state: await reply.blob() });
      try {
        await returned.expect('RESUMED');
        returned.machine.write('browser');
        await returned.expect('BROWSER');
      } finally {
        returned.machine.close();
      }
    }
    const fork = await open(assets, { kind: 'checkpoint', state: checkpoint });
    try {
      first.machine.write('ab');
      fork.machine.write('xz');
      await Promise.all([first.expect('AB'), fork.expect('XZ')]);
    } finally {
      fork.machine.close();
    }
  } finally {
    first.machine.close();
  }
}

try {
  const result = await prove();
  await fetch('/result', { method: 'POST', body: result ?? 'pass' });
} catch (error) {
  await fetch('/result', { method: 'POST', body: String(error.message).slice(0, 256) });
}
