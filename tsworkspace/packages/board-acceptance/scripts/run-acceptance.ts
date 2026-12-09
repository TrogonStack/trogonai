import { execFileSync } from 'node:child_process';
import { lstat, readFile, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

import { z } from 'zod';

import { acceptanceInputSchema, acceptanceReportSchema, runAcceptance } from './acceptance.ts';

const metadataModeSchema = z.enum(['auto', 'source', 'bundle']);
const argumentsSchema = z.strictObject({
  mode: metadataModeSchema,
  report: z.string().min(1).optional(),
});
const sourceMetadataSchema = z.object({
  source: z.object({ commit: z.string().regex(/^[a-f0-9]{40}$/), dirty: z.boolean() }),
});
const failures = {
  arguments: { code: 'invalid_arguments', message: 'Board acceptance arguments are invalid.' },
  metadata: { code: 'metadata_failed', message: 'Board acceptance source or bundle metadata could not be loaded.' },
  execution: { code: 'execution_failed', message: 'Board acceptance execution failed.' },
  report: { code: 'report_write_failed', message: 'Board acceptance report could not be written.' },
} as const;
export const launcherDiagnosticSchema = z.strictObject({
  status: z.literal('failed'),
  stage: z.enum(['arguments', 'metadata', 'execution', 'report']),
  code: z.enum(['invalid_arguments', 'metadata_failed', 'execution_failed', 'report_write_failed']),
  message: z.enum(Object.values(failures).map(({ message }) => message)),
});

function git(packageDirectory: string, args: string[]) {
  return execFileSync('git', args, {
    cwd: packageDirectory,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
  }).trim();
}

async function trackedSource(packageDirectory: string): Promise<boolean> {
  try {
    if (!(await lstat(resolve(packageDirectory, 'tsconfig.json'))).isFile()) return false;
    git(packageDirectory, [
      'ls-files',
      '--error-unmatch',
      '--',
      'package.json',
      'tsconfig.json',
      'scripts/run-acceptance.ts',
    ]);
    return true;
  } catch {
    return false;
  }
}

export async function sourceMetadata(
  packageDirectory: string,
  mode: z.input<typeof metadataModeSchema> = 'auto',
): Promise<z.infer<typeof acceptanceInputSchema>> {
  const selected = metadataModeSchema.parse(mode);
  if (selected === 'source' || (selected === 'auto' && (await trackedSource(packageDirectory)))) {
    return acceptanceInputSchema.parse({
      source: {
        revision: git(packageDirectory, ['rev-parse', 'HEAD']),
        dirty: Boolean(git(packageDirectory, ['status', '--porcelain=v1', '--untracked-files=normal'])),
      },
    });
  }
  const provenance = sourceMetadataSchema.parse(
    JSON.parse(await readFile(resolve(packageDirectory, '../provenance.json'), 'utf8')),
  );
  return acceptanceInputSchema.parse({
    source: { revision: provenance.source.commit, dirty: provenance.source.dirty },
  });
}

export async function runAcceptanceCommand(
  argv: string[],
  packageDirectory: string,
  io = {
    stdout: (value: string) => {
      process.stdout.write(value);
    },
    stderr: (value: string) => {
      process.stderr.write(value);
    },
  },
  execute: typeof runAcceptance = runAcceptance,
): Promise<number> {
  let stage: keyof typeof failures = 'arguments';
  try {
    const { values } = parseArgs({
      args: argv,
      options: { source: { type: 'boolean' }, bundle: { type: 'boolean' }, report: { type: 'string' } },
    });
    if (values.source && values.bundle) throw new Error('conflicting_metadata_modes');
    const args = argumentsSchema.parse({
      mode: values.source ? 'source' : values.bundle ? 'bundle' : 'auto',
      ...(values.report === undefined ? {} : { report: values.report }),
    });
    stage = 'metadata';
    const input = await sourceMetadata(packageDirectory, args.mode);
    stage = 'execution';
    const report = acceptanceReportSchema.parse(await execute(input));
    const output = JSON.stringify(report, null, 2) + '\n';
    stage = 'report';
    if (args.report) await writeFile(args.report, output);
    else io.stdout(output);
    return report.status === 'passed' ? 0 : 1;
  } catch {
    io.stderr(JSON.stringify(launcherDiagnosticSchema.parse({ status: 'failed', stage, ...failures[stage] })) + '\n');
    return 1;
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await runAcceptanceCommand(
    process.argv.slice(2),
    resolve(dirname(fileURLToPath(import.meta.url)), '..'),
  );
}
