import { chmodSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join } from 'node:path';

import { afterEach, expect, it, onTestFinished, vi } from 'vitest';

import { localhostTLS } from './localhost-tls.ts';

afterEach(() => vi.unstubAllEnvs());

const certificate = '-----BEGIN CERTIFICATE-----\nleaf\n-----END CERTIFICATE-----\n';
const key = '-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----\n';

// Like mkcert, the stub opens the paths it is given, which Linux refuses for a socket.
function stubMkcert(issue: string) {
  const root = mkdtempSync(join(tmpdir(), 'localhost-tls-'));
  onTestFinished(() => rmSync(root, { recursive: true, force: true }));
  writeFileSync(join(root, 'rootCA.pem'), '');
  writeFileSync(join(root, 'rootCA-key.pem'), '');
  const stub = join(root, 'mkcert');
  writeFileSync(stub, `#!/bin/sh\nif [ "$1" = -CAROOT ]; then echo '${root}'; exit; fi\n${issue}\n`);
  chmodSync(stub, 0o700);
  vi.stubEnv('PATH', root + delimiter + process.env.PATH);
}

it('returns the certificate and key mkcert writes to the paths it is given', () => {
  stubMkcert(`printf %s '${certificate}' > "$3"\nprintf %s '${key}' >> "$5"`);
  const tls = localhostTLS();
  expect(tls.cert.toString()).toBe(certificate);
  expect(tls.key.toString()).toBe(key);
});

it('reports why mkcert could not issue a certificate', () => {
  stubMkcert("echo 'ERROR: failed to save certificate' >&2; exit 1");
  expect(() => localhostTLS()).toThrow('Could not issue localhost certificate: ERROR: failed to save certificate');
});
