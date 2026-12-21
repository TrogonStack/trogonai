import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';

import { describe, expect, it } from 'vitest';

import { reactionCatalog } from './reaction-catalog';

// Board validates reactions against its own picker list; the Console catalog must offer the same IDs
// in the same order, or the picker would offer reactions Board rejects.
function boardConstants(): string {
  const file = join('rsworkspace', 'crates', 'board', 'board-domain', 'src', 'constants.rs');
  for (let directory = process.cwd(); ; directory = dirname(directory)) {
    if (existsSync(join(directory, file))) return join(directory, file);
    if (dirname(directory) === directory) throw new Error(`${file} not found above ${process.cwd()}`);
  }
}

function pickerIds(source: string): string[] {
  const block = /PICKER_IDS: &\[&str\] = &\[([\s\S]*?)\];/.exec(source)?.[1];
  if (!block) throw new Error('PICKER_IDS not found in constants.rs');
  return [...block.matchAll(/"([^"]+)"/g)].map((match) => match[1]!);
}

describe('reaction catalog', () => {
  it('matches the Board picker IDs in order', () => {
    const ids = pickerIds(readFileSync(boardConstants(), 'utf8'));
    expect(ids.length).toBeGreaterThan(100);
    expect(reactionCatalog.map(([id]) => id)).toEqual(ids);
  });

  it('gives every reaction one glyph', () => {
    for (const [id, glyph] of reactionCatalog) {
      expect(glyph, id).toMatch(/^\p{Extended_Pictographic}|^\p{Regional_Indicator}|^[\d#*]⃣?/u);
      expect(glyph.endsWith('\u{fe0f}'), id).toBe(false);
    }
    expect(new Set(reactionCatalog.map(([, glyph]) => glyph)).size).toBe(reactionCatalog.length);
  });
});
