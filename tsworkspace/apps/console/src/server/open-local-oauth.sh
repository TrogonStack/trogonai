#!/bin/sh
set -eu

case "${1:-}" in
  relay|local) mode="$1" ;;
  *) echo 'Choose pnpm run open:oauth or pnpm run open:oauth:local.' >&2; exit 1 ;;
esac

chrome='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
if [ ! -x "$chrome" ]; then
  echo 'Google Chrome is required in /Applications.' >&2
  exit 1
fi

port=8443
if [ "$mode" = local ]; then port="${TROGONAI_LOCAL_CONSOLE_PORT:-8444}"; fi
case "$port" in ''|*[!0-9]*|0*|??????*) exit 1 ;; esac
[ "$port" -ge 1024 ] && [ "$port" -le 65535 ] || exit 1
url="https://localhost:$port/provider-settings?view=personal"
ca="$(mkcert -CAROOT)/rootCA.pem"

# Pin only the leaf key from the same verified connection that served Provider Settings.
pin=$(node --input-type=module - "$url" "$ca" "$mode" <<'NODE'
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { readFileSync } from 'node:fs';
import { get } from 'node:https';
import { matchesProviderPage } from './src/server/provider-console.ts';

const mode = process.argv[4];

try {
  const request = get(process.argv[2], {
    ca: readFileSync(process.argv[3]), family: 4, agent: false, rejectUnauthorized: true,
    signal: AbortSignal.timeout(5000),
  });
  const [response] = await once(request, 'response');
  const certificate = response.socket.getPeerX509Certificate();
  let page = '';
  for await (const part of response) page += part;
  if (response.statusCode !== 200 || !matchesProviderPage(page, mode)) {
    throw new Error('Unexpected Console');
  }
  const key = certificate.publicKey.export({ type: 'spki', format: 'der' });
  process.stdout.write(createHash('sha256').update(key).digest('base64'));
} catch {
  const command = mode === 'relay' ? 'pnpm run serve:oauth' : 'mise run provider-demo:up';
  console.error('Cannot verify the requested Console mode. Check mkcert and run %s.', command);
  process.exitCode = 1;
}
NODE
)

if [ "$mode" = local ]; then
  # Keep browser state in a dedicated directory for this local deployment.
  umask 077
  profile=$(node --input-type=module - <<'NODE'
import { lstatSync, mkdirSync, realpathSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { deploymentKey } from './src/plan-deployment.ts';
import { loadPlanDeployment } from './src/server/plan-config.ts';

function check(path, privateDir) {
  const dir = lstatSync(path);
  if (!dir.isDirectory() || dir.uid !== process.getuid() ||
      (dir.mode & 0o022) || (privateDir && (dir.mode & 0o777) !== 0o700)) {
    throw new Error();
  }
}

try {
  const deployment = loadPlanDeployment(process.env.TROGONAI_CONSOLE_CONFIG_FILE);
  let path = homedir();
  if (realpathSync(path) !== path) throw new Error();
  check(path, false);
  // Check each parent before creating a child. Never follow links or repair permissions.
  for (const name of ['.local', 'share', 'trogonai', 'console', '.chrome-local-' + deploymentKey(deployment)]) {
    path = join(path, name);
    try {
      mkdirSync(path, { mode: 0o700 });
    } catch (error) {
      if (error.code !== 'EEXIST') throw error;
    }
    check(path, name === 'console' || name.startsWith('.chrome-local-'));
  }
  process.stdout.write(path);
} catch {
  console.error('Cannot open a private Chrome profile. Check the local Console configuration and directory permissions.');
  process.exitCode = 1;
}
NODE
)
else
  profile=$(mktemp -d "${TMPDIR:-/tmp}/trogonai-chrome.XXXXXXXX")
  trap 'rm -rf "$profile"' EXIT
fi

# Parse the exit before Chrome starts so sh never resumes reading a changed file.
{
  "$chrome" --user-data-dir="$profile" --no-first-run --no-default-browser-check \
    --ignore-certificate-errors-spki-list="$pin" --new-window "$url" >/dev/null 2>&1
  exit 0
}
