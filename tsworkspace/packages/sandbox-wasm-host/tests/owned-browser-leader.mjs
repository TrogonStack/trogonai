import { spawn } from 'node:child_process';
import { closeSync } from 'node:fs';

const [stdioMode, executable, ...args] = process.argv.slice(2);
let settled = false;
process.on('SIGTERM', () => {});
const lease = setInterval(() => {}, 1000);
process.on('message', (message) => {
  if (message?.event === 'release-leader' && settled) {
    clearInterval(lease);
    process.exit(0);
  }
});
const debuggingPipe = stdioMode === 'debugging-pipe';
const child = spawn(executable, args, { stdio: debuggingPipe ? ['ignore', 'ignore', 'ignore', 3, 4] : 'ignore' });
if (debuggingPipe) {
  // Only the browser should hold its ends of the debugging transport.
  closeSync(3);
  closeSync(4);
}
child.once('error', (error) => {
  settled = true;
  process.send?.({ event: 'browser-spawn-error', code: error.code }, () => {});
});
child.once('exit', (code, signal) => {
  settled = true;
  process.send?.({ event: 'browser-exit', code, signal }, () => {});
});
