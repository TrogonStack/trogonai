import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { connect } from 'node:tls';

import { chromium, type Browser } from 'playwright-core';

import { runScenario } from './browser-scenario.ts';

// Trust only the two keys served by this run. Node verifies the peers with
// the disposable fixture roots before Chromium receives their public pins.
async function pin(endpoint: URL) {
  const socket = connect({
    host: '127.0.0.1',
    port: Number(endpoint.port),
    servername: endpoint.hostname === 'localhost' ? 'localhost' : undefined,
  });
  try {
    await once(socket, 'secureConnect', { signal: AbortSignal.timeout(5000) });
    const peer = socket.getPeerX509Certificate();
    if (!peer || !socket.authorized) throw new Error('Unverified fixture');
    return createHash('sha256')
      .update(peer.publicKey.export({ type: 'spki', format: 'der' }))
      .digest('base64');
  } finally {
    socket.destroy();
  }
}

let step = 'fixture setup';

async function signIn(browser: Browser, origin: string, issuer: URL, account: string) {
  step = 'open Teams';
  const context = await browser.newContext();
  context.setDefaultTimeout(12_000);
  const page = await context.newPage();
  await page.goto(origin + '/teams');
  step = 'start sign-in';
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
  step = 'select fixture identity';
  await page.waitForURL((url) => url.origin === issuer.origin && url.pathname === '/oidc/authorize');
  await page.getByRole('link', { name: account, exact: true }).click();
  step = 'return to Teams';
  await page.waitForURL(origin + '/teams');
  await page.getByLabel('Project ID').waitFor();
  return page;
}

async function main() {
  const executablePath = process.env.CHROME_BIN;
  const description = process.env.TROGONAI_TEAMS_ACCEPTANCE_STACK;
  if (!executablePath || !description) throw new Error('Missing browser fixture');
  const stack = JSON.parse(description);
  const origin = new URL(stack.console);
  const issuer = new URL(stack.issuer);
  const control = new URL(stack.control);
  if (
    !/^https:\/\/localhost:\d+$/.test(origin.origin) ||
    !/^https:\/\/127\.0\.0\.1:\d+$/.test(issuer.origin) ||
    !/^http:\/\/127\.0\.0\.1:\d+$/.test(control.origin)
  )
    throw new Error('Expected loopback services');

  const pins = await Promise.all([pin(origin), pin(issuer)]);
  step = 'launch Chrome';
  const browser = await chromium.launch({
    executablePath,
    chromiumSandbox: true,
    args: ['--ignore-certificate-errors-spki-list=' + pins.join(',')],
    env: { HOME: process.env.HOME, PATH: process.env.PATH, TMPDIR: process.env.TMPDIR },
  });
  try {
    const owner = await signIn(browser, origin.origin, issuer, 'owner.example');
    const member = await signIn(browser, origin.origin, issuer, 'member.example');
    step = 'initial conversation';
    await runScenario(owner, member, async (action) => {
      step = action;
      const reply = await fetch(control.href + '/' + action, {
        method: 'POST',
        redirect: 'error',
        signal: AbortSignal.timeout(30_000),
      });
      if (reply.status !== 204) throw new Error('Control failed');
      step = 'after ' + action;
    });
  } finally {
    await browser.close();
  }
}

try {
  await main();
} catch (error) {
  // Browser errors can include OAuth redirect queries or page contents.
  const location = error instanceof Error ? error.stack?.match(/browser-(?:runner|scenario)\.ts:\d+:\d+/) : undefined;
  console.error('Teams browser acceptance failed during %s (%s).', step, location?.[0] ?? 'browser');
  process.exitCode = 1;
}
