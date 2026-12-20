import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { checkFile, checkRepository } from '../../.config/mise/lib/check-esm.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const REQ = `${'req'}${'uire'}`;
const MOD_EXPORTS = `${'module'}.${'exports'}`;
const CJS_EXT = `.${'cjs'}`;
const CTS_EXT = `.${'cts'}`;

test('rejects CommonJS file extensions', () => {
  assert.equal(checkFile(`foo/bar${CJS_EXT}`, '').length, 1);
  assert.equal(checkFile(`foo/bar${CTS_EXT}`, '').length, 1);
});

test('rejects package.json without type=module', () => {
  assert.equal(checkFile('pkg/package.json', '{"name":"pkg"}').length, 1);
  assert.deepEqual(checkFile('pkg/package.json', '{"name":"pkg","type":"module"}'), []);
});

test('rejects CommonJS calls, exports, cjs references, multiline calls, and CommonJS tsconfig', () => {
  assert.equal(checkFile('pkg/index.mjs', `const fs = ${REQ}('node:fs');\n`).length, 1);
  assert.equal(checkFile('pkg/index.mjs', `const fs = ${REQ}\n  ('node:fs');\n`).length, 1);
  assert.equal(checkFile('pkg/index.mjs', `const fs = ${REQ}(\n  'node:fs'\n);\n`).length, 1);
  assert.equal(checkFile('pkg/index.mjs', `${MOD_EXPORTS} = {};\n`).length, 1);
  assert.equal(checkFile('pkg/index.mjs', `import x from './a${CJS_EXT}';\n`).length, 1);
  assert.equal(checkFile('pkg/tsconfig.json', '{"compilerOptions":{"module":"CommonJS"}}').length, 1);
  assert.deepEqual(checkFile('pkg/index.mjs', `import fs from 'node:fs';\ncaps.${REQ}('fork');\n`), []);
});

test('allowlist is scoped per rule rather than bypassing the whole file', () => {
  const bazelBuild = '.config/bazel/BUILD.bazel';
  assert.deepEqual(checkFile(bazelBuild, `src = "tool${CJS_EXT}"\n`), []);
  assert.equal(checkFile(bazelBuild, `const fs = ${REQ}('node:fs');\n`).length, 1);
  assert.equal(checkFile(bazelBuild, `${MOD_EXPORTS} = {};\n`).length, 1);
});

test('non-JS files catch embedded single-specifier CommonJS calls without false positives on Python/Rust helpers', () => {
  assert.deepEqual(checkFile('scripts/gate.py', `${REQ}(\n  "error" not in data,\n  "failed"\n)\n`), []);
  assert.deepEqual(checkFile('src/lib.rs', `fn ${REQ}(name: &str) {}\n`), []);
  assert.equal(checkFile('scripts/run.sh', `node -e "const fs = ${REQ}('node:fs')"\n`).length, 1);
  assert.equal(
    checkFile('.config/mise/tasks/check/example', `#!/usr/bin/env bash\nnode -e "${REQ}('node:fs')"\n`).length,
    1,
  );
});

test('workflows must use jdx/mise-action instead of setup-node or pnpm/action-setup', () => {
  const setupNode = `${'actions'}/setup-node`;
  const pnpmSetup = `${'pnpm'}/action-setup`;
  assert.equal(checkFile('.github/workflows/example.yml', `steps:\n  - uses: ${setupNode}@v7\n`).length, 1);
  assert.equal(checkFile('.github/workflows/example.yml', `steps:\n  - uses: "${pnpmSetup}@v5"\n`).length, 1);
  assert.equal(
    checkFile('.github/workflows/example.yml', `steps:\n  - name: Node\n    uses: '${setupNode}@abc123'\n`).length,
    1,
  );
  assert.equal(checkFile('.github/workflows/example.yml', `steps:\n  - {uses: ${setupNode}@v4}\n`).length, 1);
  assert.equal(
    checkFile('.github/workflows/example.yml', `steps:\n  - { name: setup, "uses": '${pnpmSetup}@v4' }\n`).length,
    1,
  );
  assert.equal(checkFile('.github/workflows/example.yml', `steps:\n  - "uses": ${setupNode}@v4\n`).length, 1);
  assert.equal(
    checkFile('.github/workflows/example.yml', `steps:\n  - uses: >-\n      ${setupNode}@v4\n`).length,
    1,
  );
  assert.equal(
    checkFile('.github/workflows/example.yml', `steps:\n  - uses:\n      ${pnpmSetup}@v4\n`).length,
    1,
  );
  assert.deepEqual(
    checkFile(
      '.github/workflows/example.yml',
      [
        `# Do not use ${setupNode} or ${pnpmSetup}; pin tools in mise.`,
        'steps:',
        `  - name: Install Node with mise instead of ${setupNode}`,
        '    uses: jdx/mise-action@v5',
        '  - name: Write workflow fixture',
        '    run: |',
        "      cat <<'EOF' > fixture.yml",
        '      steps:',
        `        - uses: ${setupNode}@v4`,
        `        - uses: ${pnpmSetup}@v4`,
        '      EOF',
        '',
      ].join('\n'),
    ),
    [],
  );
});

test('PR validation and full lint CI tasks both enforce check:esm', () => {
  const validatePr = readFileSync(
    path.join(ROOT, '.config/mise/tasks/github/workflows/ci-bazel/validate-pr'),
    'utf8',
  );
  const ciLint = readFileSync(
    path.join(ROOT, '.config/mise/tasks/github/workflows/ci-bazel/lint'),
    'utf8',
  );
  assert.match(validatePr, /mise run --skip-tools check:esm/);
  assert.match(ciLint, /mise run --skip-tools check:esm/);
});

test('repository has zero CommonJS violations', () => {
  assert.deepEqual(checkRepository(ROOT), []);
});
