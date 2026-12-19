import { darwinExecutionMode } from './darwin-target.mjs';

const nativeTransform = `sed 's/^Hello, World!$/Goodbye, World!/' "$1" > "$2" && cat "$2" || exit 1; printf diagnostic >&2; exit 7`;
const printFile = `while IFS= read -r line || [ -n "$line" ]; do printf '%s\\n' "$line"; done < "$1"`;
const wasmTransform = `while IFS= read -r line || [ -n "$line" ]; do if [ "$line" = 'Hello, World!' ]; then printf '%s\\n' 'Goodbye, World!'; else printf '%s\\n' "$line"; fi; done < "$1" > "$2" && while IFS= read -r line || [ -n "$line" ]; do printf '%s\\n' "$line"; done < "$2" || exit 1; printf diagnostic >&2; exit 7`;

export function darwinWorkerCommands(env = process.env) {
  if (darwinExecutionMode(env) === 'wasm') {
    return {
      transform: wasmTransform,
      printFile: { cmd: '/bin/sh', args: ['-c', printFile, 'sh'] },
      remove: { kind: 'structured' },
      wait: {
        cmd: '/bin/sh',
        args: ['-c', 'read ignored'],
        detached: true,
        stdin: 'interactive',
      },
    };
  }
  return {
    transform: nativeTransform,
    printFile: { cmd: '/bin/cat', args: [] },
    remove: { kind: 'command', cmd: '/bin/rm', args: ['-f'] },
    wait: { cmd: '/bin/sh', args: ['-c', 'exec sleep 300'], detached: true },
  };
}
