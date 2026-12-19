import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

import { describe, expect, it } from 'vitest';

import { evaluateSnippet, extractBlock, TypeScriptLoader } from './loader.ts';

const SOURCE = `class Example {
  keep() { return 1; }
  async target(argument: string): Promise<number> {
    if (argument) { return { nested: true }.nested ? 1 : 2; }
    return 0;
  }
  other() { return 3; }
}`;

describe('extractBlock', () => {
  it('returns the method with balanced braces', () => {
    const block = extractBlock(SOURCE, /async target\(/, /Promise<number> \{/);
    expect(block.startsWith('async target(')).toBe(true);
    expect(block.endsWith('}')).toBe(true);
    expect(block).not.toContain('other()');
  });

  it('fails when the start is missing', () => {
    expect(() => extractBlock(SOURCE, /missing\(/, /\{/)).toThrow();
  });
});

describe('evaluateSnippet', () => {
  it('runs transpiled code against the given scope', () => {
    expect(evaluateSnippet('return offset + 1;', { offset: 41 })).toBe(42);
  });
});

describe('TypeScriptLoader', () => {
  it('loads TypeScript files as ESM with relative imports, externals, and overrides', async () => {
    const dir = mkdtempSync(path.join(tmpdir(), 'slack-bolt-loader-'));
    try {
      const overridePath = path.join(dir, 'overridden.ts');
      writeFileSync(overridePath, 'export const label = "original";\n');
      writeFileSync(
        path.join(dir, 'helper.ts'),
        'export function add(a: number, b: number): number { return a + b; }\n',
      );
      const entryPath = path.join(dir, 'entry.ts');
      writeFileSync(
        entryPath,
        [
          "import { add } from './helper';",
          "import { label } from './overridden';",
          "import { factor } from 'synthetic-ext';",
          'export const result = `${label}:${add(2, 3) * factor}`;',
        ].join('\n'),
      );

      const loader = new TypeScriptLoader({
        externals: { 'synthetic-ext': { factor: 4 } },
        overrides: new Map([[overridePath, { label: 'overridden' }]]),
      });
      try {
        const mod = await loader.load(entryPath);
        expect(mod.result).toBe('overridden:20');
      } finally {
        loader.close();
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
