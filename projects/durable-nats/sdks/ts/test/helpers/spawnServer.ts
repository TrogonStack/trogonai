import { spawn, type ChildProcess } from "node:child_process";

const _alive = new Set<ChildProcess>();
const _output = new WeakMap<ChildProcess, { text: string }>();

process.on("exit", () => {
  for (const child of _alive) {
    try { child.kill("SIGKILL"); } catch { /* ignore */ }
  }
});

function _waitForExit(child: ChildProcess): Promise<void> {
  return new Promise((resolve) => {
    if (child.exitCode !== null || child.signalCode !== null) {
      resolve();
      return;
    }
    child.once("exit", () => resolve());
  });
}

export function outputOf(child: ChildProcess): string {
  return _output.get(child)?.text ?? "";
}

export function spawnServer(binary: string, args: string[]): ChildProcess {
  const child = spawn(binary, args, { stdio: "pipe" });
  _alive.add(child);
  const buffer = { text: "" };
  _output.set(child, buffer);
  child.stdout?.on("data", (d: Buffer) => { buffer.text += d.toString(); });
  child.stderr?.on("data", (d: Buffer) => { buffer.text += d.toString(); });
  child.once("exit", () => _alive.delete(child));
  return child;
}

export async function killServer(child: ChildProcess | undefined): Promise<void> {
  if (!child) return;
  _alive.delete(child);
  if (child.exitCode !== null || child.signalCode !== null) return;
  try { child.kill("SIGTERM"); } catch { return; }
  const exitPromise = _waitForExit(child);
  const timer = setTimeout(() => {
    try { child.kill("SIGKILL"); } catch { /* ignore */ }
  }, 2000);
  await exitPromise;
  clearTimeout(timer);
}
