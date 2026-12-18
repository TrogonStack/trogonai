import { execFile } from 'node:child_process';
import { promisify } from 'node:util';

export async function identity(audience = 'spiffe://provider.test/gateway') {
  try {
    const { stdout } = await promisify(execFile)(
      '/usr/local/bin/spire-agent',
      ['api', 'fetch', 'jwt', '-socketPath', '/run/spire/agent.sock', '-audience', audience, '-output', 'json'],
      { timeout: 8000, maxBuffer: 65536 },
    );
    const [{ svids }] = JSON.parse(stdout);
    if (svids.length !== 1 || !svids[0].svid) throw new Error();
    return svids[0].svid;
  } catch {
    throw new Error('Cannot obtain the worker identity from SPIRE.');
  }
}
