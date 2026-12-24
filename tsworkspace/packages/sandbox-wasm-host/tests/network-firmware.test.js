import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';

import { CoreMachine } from '../src/machine.js';

const core = process.env.SANDBOX_ARM64_CORE;
const mirror = process.env.SANDBOX_ARM64_NETWORK_FIRMWARE;
const discovery = process.env.SANDBOX_ARM64_DISCOVERY_FIRMWARE;

async function receipt(firmware, network, expected) {
  const [module, kernel] = await Promise.all([core, firmware].map(async (path) => new Blob([await readFile(path)])));
  const machine = await CoreMachine.open(
    { module, disk: { size: 8192, chunkBytes: 4096, compression: 'raw', chunks: new Map() } },
    { kind: 'cold', memoryMiB: 2, kernel, initrd: new Blob([new Uint8Array(1)]), arguments: '', initrdGzip: false },
    { network },
  );
  let output = '';
  try {
    for (let batch = 0; batch < 64; batch++) {
      const result = await machine.step();
      if (result.output) output += new TextDecoder().decode(result.output);
      assert.equal(result.halted, false, `guest halted at ${result.exit?.programCounter}`);
      if (output.length >= expected.length) {
        assert.equal(output, expected);
        return;
      }
    }
    assert.fail(`guest did not produce its bounded network receipt: ${output}`);
  } finally {
    machine.close();
  }
}

test(
  'compiled HTTP guest obtains its exact response through the PCI network and package mirror',
  {
    skip: !core || !mirror,
    timeout: 45000,
  },
  async () => {
    await receipt(
      mirror,
      { mirror: new Map([['/fixture', new Blob(['net-proof-ok'])]]) },
      'HTTP guest received net-proof-ok\n',
    );
  },
);

test(
  'compiled HTTP guest retains an explicit network refusal without a mirror grant',
  {
    skip: !core || !mirror,
    timeout: 45000,
  },
  async () => {
    await receipt(mirror, {}, 'relay refused\n');
  },
);

test(
  'compiled discovery guest retains DHCP DNS and the hostname grant boundary',
  {
    skip: !core || !discovery,
    timeout: 45000,
  },
  async () => {
    await receipt(
      discovery,
      {},
      'DHCP ACK 10.0.2.15 gateway 10.0.2.2 DNS 10.0.2.3\nDNS fixture.test 198.18.0.1\nrelay refused\n',
    );
  },
);
