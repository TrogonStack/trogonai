import { spawn } from 'node:child_process';

const [executable, ...args] = process.argv.slice(2);
let settled = false;
process.on('SIGTERM', () => {});
const lease = setInterval(() => {}, 1000);
process.on('message', (message) => {
  if (message?.event === 'release-leader' && settled) {
    clearInterval(lease);
    process.exit(0);
  }
});
const child = spawn(executable, args, { stdio: 'ignore' });
child.once('error', (error) => {
  settled = true;
  process.send?.({ event: 'browser-spawn-error', code: error.code }, () => {});
});
child.once('exit', (code, signal) => {
  settled = true;
  process.send?.({ event: 'browser-exit', code, signal }, () => {});
});
