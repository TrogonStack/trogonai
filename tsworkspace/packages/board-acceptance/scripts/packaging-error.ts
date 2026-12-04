import { z } from 'zod';

const failures = {
  invalid_configuration: ['configuration', 'Invalid packaging command or configuration'],
  unsupported_target: ['configuration', 'Packaging supports the current host target only'],
  native_binary_format: ['native', 'Native artifact has a malformed or unsupported executable header'],
  native_binary_architecture: ['native', 'Native artifact architecture differs from the configured target'],
  native_binary_type: ['native', 'Native artifact is not an executable'],
  output_exists: ['output', 'The final output directory already exists'],
  output_parent_symlink: ['output', 'Output parent must not be a symlink'],
  bundle_link_escape: ['archive', 'Bundle contains a symlink outside its root'],
  file_changed: ['source', 'File changed during inspection'],
  unsupported_filesystem_entry: ['source', 'Expected a regular file or source symlink'],
  source_capture_failed: ['source', 'Source snapshot could not be captured'],
  source_link_escape: ['source', 'Source symlink points outside the captured repository'],
  dependency_install_failed: ['dependencies', 'Offline dependency closure is unavailable or inconsistent'],
  build_failed: ['build', 'The captured hosting source did not build'],
  deploy_failed: ['deploy', 'The captured hosting dependency closure could not be deployed'],
  acceptance_failed: ['acceptance', 'Packaged mock acceptance did not pass'],
  archive_failed: ['archive', 'The package archive could not be assembled'],
  publish_failed: ['output', 'The completed package could not be published'],
  filesystem_failed: ['filesystem', 'Packaging filesystem operation failed'],
} as const;

export type PackagingErrorCode = keyof typeof failures;

export class PackagingError extends Error {
  readonly code: PackagingErrorCode;
  readonly stage: (typeof failures)[PackagingErrorCode][0];

  constructor(code: PackagingErrorCode, cause?: unknown) {
    super(failures[code][1], { cause });
    this.name = 'PackagingError';
    this.code = code;
    this.stage = failures[code][0];
  }
}

const failureSchema = z.strictObject({
  status: z.literal('failed'),
  stage: z.enum([
    'configuration',
    'native',
    'source',
    'dependencies',
    'build',
    'deploy',
    'acceptance',
    'archive',
    'output',
    'filesystem',
  ]),
  code: z.enum(Object.keys(failures) as [PackagingErrorCode, ...PackagingErrorCode[]]),
  message: z.string(),
});

export function packagingFailure(error: unknown): z.infer<typeof failureSchema> {
  const failure =
    error instanceof PackagingError
      ? error
      : new PackagingError(error instanceof z.ZodError ? 'invalid_configuration' : 'filesystem_failed');
  return failureSchema.parse({ status: 'failed', stage: failure.stage, code: failure.code, message: failure.message });
}
