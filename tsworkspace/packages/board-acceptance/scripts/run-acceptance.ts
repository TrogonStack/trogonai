import { execFileSync } from 'node:child_process';
import { readFile, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { z } from 'zod';

import { acceptanceInputSchema, acceptanceReportSchema, runAcceptance } from './acceptance.ts';

const argumentsSchema = z.union([z.tuple([]), z.tuple([z.literal('--report'), z.string().min(1)])]);
const sourceMetadataSchema = z.object({
  source: z.object({ commit: z.string().regex(/^[a-f0-9]{40}$/), dirty: z.boolean() }),
});

export async function sourceMetadata(packageDirectory: string): Promise<z.infer<typeof acceptanceInputSchema>> {
  try {
    const provenance = sourceMetadataSchema.parse(
      JSON.parse(await readFile(resolve(packageDirectory, '../provenance.json'), 'utf8')),
    );
    return acceptanceInputSchema.parse({
      source: { revision: provenance.source.commit, dirty: provenance.source.dirty },
    });
  } catch (error) {
    if (!(error instanceof Error && 'code' in error && error.code === 'ENOENT')) throw error;
  }
  const git = (args: string[]) =>
    execFileSync('git', args, { cwd: packageDirectory, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();
  return acceptanceInputSchema.parse({
    source: {
      revision: git(['rev-parse', 'HEAD']),
      dirty: Boolean(git(['status', '--porcelain=v1', '--untracked-files=normal'])),
    },
  });
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const args = argumentsSchema.parse(process.argv.slice(2));
    const input = await sourceMetadata(resolve(dirname(fileURLToPath(import.meta.url)), '..'));
    const report = acceptanceReportSchema.parse(await runAcceptance(input));
    const output = JSON.stringify(report, null, 2) + '\n';
    if (args.length) await writeFile(args[1], output);
    else process.stdout.write(output);
    if (report.status !== 'passed') process.exitCode = 1;
  } catch {
    process.stderr.write('Board mock acceptance needs valid arguments and source or bundle provenance\n');
    process.exitCode = 1;
  }
}
