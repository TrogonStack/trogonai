import { execFile } from 'node:child_process';
import { realpath } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';
const execute = promisify(execFile);
export const safariDriverPath = '/usr/bin/safaridriver';
export const safariHTTPServicePath =
  '/System/Library/PrivateFrameworks/WebDriver.framework/Versions/A/XPCServices/com.apple.WebDriver.HTTPService.xpc/Contents/MacOS/com.apple.WebDriver.HTTPService';
export function safariCodeIdentityArguments(path, identifier, ignoreResources = false) {
  return [
    '--verify',
    ...(ignoreResources ? ['--ignore-resources'] : []),
    '-R',
    '=anchor apple and identifier "' + identifier + '"',
    path,
  ];
}
export async function verifySafariCodeIdentity(path, identifier, ignoreResources, executeCommand = execute) {
  try {
    await executeCommand('/usr/bin/codesign', safariCodeIdentityArguments(path, identifier, ignoreResources), {
      timeout: 500,
      maxBuffer: 4096,
    });
    return true;
  } catch {
    return false;
  }
}
export async function safariProcessIdentity(pid, executeCommand = execute, resolvePath = realpath) {
  const { stdout } = await executeCommand(
    '/bin/ps',
    ['-p', String(pid), '-o', 'pid=', '-o', 'ppid=', '-o', 'uid=', '-o', 'lstart=', '-o', 'comm='],
    { timeout: 250, maxBuffer: 2048, env: { ...process.env, LC_ALL: 'C' } },
  );
  const fields = stdout.match(
    /^\s*([1-9][0-9]*)\s+([0-9]+)\s+([0-9]+)\s+([A-Z][a-z]{2}\s+[A-Z][a-z]{2}\s+[0-9]{1,2}\s+[0-9]{2}:[0-9]{2}:[0-9]{2}\s+[0-9]{4})\s+(\/[^\r\n]+)\s*$/,
  );
  if (!fields || Number(fields[1]) !== pid || !fields.slice(1, 4).every((v) => Number.isSafeInteger(Number(v))))
    throw new Error('Safari process identity unavailable');
  return {
    pid,
    ppid: Number(fields[2]),
    uid: Number(fields[3]),
    startTime: fields[4],
    executable: await resolvePath(fields[5].trimEnd()),
  };
}
export async function verifySafariPlatformListener(
  { port, childPid, owners, parentPid = process.pid, uid = process.getuid() },
  { inspectProcess = safariProcessIdentity, verifyCode = verifySafariCodeIdentity, resolvePath = realpath } = {},
) {
  if (
    !Number.isInteger(port) ||
    port < 1 ||
    port > 65535 ||
    !Number.isSafeInteger(childPid) ||
    childPid < 1 ||
    !Number.isInteger(uid) ||
    !owners.length ||
    owners.length > 2
  )
    return false;
  if (owners.some((r) => !['127.0.0.1:' + port, '[::1]:' + port].includes(r.address))) return false;
  const ownerPids = [...new Set(owners.map((r) => r.pid))];
  if (
    ownerPids.length !== 1 ||
    !/^[1-9][0-9]*$/.test(ownerPids[0]) ||
    !Number.isSafeInteger(Number(ownerPids[0])) ||
    ownerPids[0] === String(childPid)
  )
    return false;
  try {
    const driver = await inspectProcess(childPid),
      service = await inspectProcess(Number(ownerPids[0]));
    if (
      driver.ppid !== parentPid ||
      driver.uid !== uid ||
      service.uid !== uid ||
      driver.executable !== (await resolvePath(safariDriverPath)) ||
      service.executable !== (await resolvePath(safariHTTPServicePath))
    )
      return false;
    if (
      !(await verifyCode(safariDriverPath, 'com.apple.safaridriver', false)) ||
      !(await verifyCode(safariHTTPServicePath, 'com.apple.WebDriver.HTTPService', true))
    )
      return false;
    const driverAgain = await inspectProcess(childPid),
      serviceAgain = await inspectProcess(service.pid);
    return (
      JSON.stringify(driver) === JSON.stringify(driverAgain) && JSON.stringify(service) === JSON.stringify(serviceAgain)
    );
  } catch {
    return false;
  }
}
export async function waitForSafariPortAbsent(port, executeCommand = execute) {
  const deadline = Date.now() + 1000;
  while (Date.now() < deadline) {
    try {
      await executeCommand('/usr/sbin/lsof', ['-nP', '-a', '-iTCP:' + port, '-sTCP:LISTEN', '-Fpn'], {
        timeout: 250,
        maxBuffer: 4096,
      });
    } catch (error) {
      if (error.code === 1 && error.stdout === '' && error.stderr === '') return true;
      return false;
    }
    await delay(50);
  }
  return false;
}
